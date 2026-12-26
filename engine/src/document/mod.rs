//! Document model v2: serializable schema, validation, traversal, and edit operations.
//!
//! The public API remains re-exported from this module while each responsibility
//! lives in its own implementation module.

mod model;
mod ops;
mod rate_ramp;
mod traversal;
mod validation;

pub use model::*;
pub use ops::*;
pub use rate_ramp::expand_rate_ramp;
pub use traversal::{effective_duration, find_clip, find_clip_mut, remove_clip};
#[cfg(test)]
pub(crate) use model::{default_color, default_font};

#[cfg(test)]
use std::collections::BTreeMap;
#[cfg(test)]
mod tests {
    use super::*;

    fn demo() -> Project {
        Project::from_json(include_str!("../../examples/demo-project.json")).unwrap()
    }

    /// Fuzz target `project_from_json` asserts this for every parsed project.
    fn assert_survives_fuzz_sequence(json: &str) {
        let Ok(p) = Project::from_json(json) else { return };
        let _ = (p.validate(), p.duration());
        Project::from_json(&p.to_json()).expect("to_json output re-parses");
    }

    #[test]
    fn demo_survives_fuzz_sequence() {
        assert_survives_fuzz_sequence(include_str!("../../examples/demo-project.json"));
    }

    /// Without serde_json's `float_roundtrip`, parsing is off by one ULP for
    /// some large numbers, so a transition just under its scene's duration
    /// could swap order after `to_json`/`from_json` and fail validation.
    #[test]
    fn near_equal_large_durations_survive_roundtrip() {
        let mut v: serde_json::Value =
            serde_json::from_str(include_str!("../../examples/demo-project.json")).unwrap();
        let scene = &mut v["scenes"][1];
        scene["duration"] = serde_json::from_str("2.0243157666569267e41").unwrap();
        scene["transition"] =
            serde_json::from_str(r#"{"duration":2.0243157666569263e41}"#).unwrap();
        let json = v.to_string();
        let p = Project::from_json(&json).expect("input is valid");
        Project::from_json(&p.to_json()).expect("to_json output re-parses");
    }

    #[test]
    fn parses_and_validates_demo() {
        let p = demo();
        assert_eq!(p.scenes.len(), 2);
        assert_eq!(p.duration(), 7.0);
        assert_eq!(p.scene_offset(1), 3.0);
    }

    #[test]
    fn roundtrips_json() {
        let p = demo();
        let p2 = Project::from_json(&p.to_json()).unwrap();
        assert_eq!(p.to_json(), p2.to_json());
    }

    #[test]
    fn rejects_duplicate_ids() {
        let mut p = demo();
        let clip = p.scenes[0].layers[0].clone();
        p.scenes[0].layers.push(clip);
        assert!(p.validate().is_err());
    }

    #[test]
    fn rejects_unknown_def_ref() {
        let mut p = demo();
        if let Some(c) = find_clip_mut(&mut p, "media-lower-third") {
            c.element = Element::CompRef { r#ref: "nope".into(), args: Default::default() };
        }
        assert!(p.validate().is_err());
    }

    #[test]
    fn detach_audio_silences_video_and_adds_overlay_clip() {
        let mut p = demo();
        let new_id = detach_audio(&mut p, "media-ball").expect("detaches");
        // Video muted.
        match &find_clip(&p, "media-ball").unwrap().element {
            Element::Video { volume, .. } => assert_eq!(*volume, 0.0),
            _ => panic!("still a video clip"),
        }
        // Audio clip exists on the detached-audio overlay with absolute time
        // (scene-media starts at 3.0, clip start 0 -> abs 3.0).
        let audio = find_clip(&p, &new_id).unwrap();
        assert_eq!(audio.start, 3.0);
        assert!(matches!(audio.element, Element::Audio { .. }));
        assert!(p.validate().is_ok());
    }

    #[test]
    fn remove_silence_splices_out_a_media_relative_gap() {
        let mut p = demo();
        let before = p.duration();
        // media-ball: scene-relative start 0, duration 4, offset 0, in the
        // scene starting at abs 3.0 -- silence at media [1.0, 2.0) is
        // abs [4.0, 5.0).
        let n = remove_silence(&mut p, "media-ball", &[(1.0, 2.0)]).expect("removes");
        assert_eq!(n, 1);
        assert!(p.validate().is_ok());
        // The scene also holds media-lower-third (fixed at [0.5, 3.5)),
        // which bounds how far the scene can shrink even though a full
        // 1s was spliced out of media-ball's own footage.
        assert_eq!(p.duration(), before - 0.5);
        let remaining = find_clip(&p, "media-ball").unwrap();
        assert_eq!(remaining.duration, 1.0); // [0,1) of the original media
    }

    #[test]
    fn remove_silence_skips_ranges_outside_the_used_media_window() {
        let mut p = demo();
        let before = p.duration();
        // Entirely past the clip's 4s duration -- nothing to remove.
        let n = remove_silence(&mut p, "media-ball", &[(10.0, 11.0)]).expect("no-op");
        assert_eq!(n, 0);
        assert_eq!(p.duration(), before);
    }

    fn rate_ramp_clip(keyframes: Vec<Keyframe>) -> Clip {
        Clip {
            id: "ramp".into(),
            start: 10.0,
            duration: 0.0,
            element: Element::Video {
                src: "assets/ball.mp4".into(),
                offset: 5.0,
                volume: 1.0,
                rate: 1.0,
            },
            transform: Default::default(),
            animations: vec![Anim {
                property: AnimProperty::Rate,
                from: 0.0,
                to: 0.0,
                start: 0.0,
                end: 0.0,
                easing: Easing::Linear,
                keyframes,
            }],
            effects: vec![],
        }
    }

    #[test]
    fn expand_rate_ramp_none_without_a_rate_animation() {
        let mut c = rate_ramp_clip(vec![]);
        c.animations.clear();
        assert!(expand_rate_ramp(&c).is_none());
    }

    #[test]
    fn expand_rate_ramp_none_with_fewer_than_two_keyframes() {
        let c = rate_ramp_clip(vec![Keyframe { t: 0.0, value: 2.0, easing: Easing::Linear }]);
        assert!(expand_rate_ramp(&c).is_none());
    }

    #[test]
    fn expand_rate_ramp_two_keyframes_one_segment() {
        // Constant 2x across [0, 4) -- media consumed = 4 * 2 = 8s.
        let c = rate_ramp_clip(vec![
            Keyframe { t: 0.0, value: 2.0, easing: Easing::Linear },
            Keyframe { t: 4.0, value: 2.0, easing: Easing::Linear },
        ]);
        let segs = expand_rate_ramp(&c).expect("expands");
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].id, "ramp-ramp0");
        assert_eq!(segs[0].start, 10.0); // clip.start + k0.t
        assert_eq!(segs[0].duration, 4.0);
        assert!(segs[0].animations.is_empty()); // Rate anim consumed, not carried over
        match &segs[0].element {
            Element::Video { rate, offset, .. } => {
                assert_eq!(*rate, 2.0);
                assert_eq!(*offset, 5.0); // base offset, first segment
            }
            _ => panic!("expected video"),
        }
    }

    #[test]
    fn expand_rate_ramp_accumulates_media_offset_across_segments() {
        // [0,2) at 1x (2s media), [2,4) at 3x (6s media) -- second
        // segment's offset must advance by the first's actual media
        // consumption, not just clip-time duration.
        let c = rate_ramp_clip(vec![
            Keyframe { t: 0.0, value: 1.0, easing: Easing::Linear },
            Keyframe { t: 2.0, value: 1.0, easing: Easing::Linear },
            Keyframe { t: 4.0, value: 3.0, easing: Easing::Linear },
        ]);
        let segs = expand_rate_ramp(&c).expect("expands");
        assert_eq!(segs.len(), 2);
        let offsets: Vec<f64> = segs
            .iter()
            .map(|s| match &s.element {
                Element::Video { offset, .. } => *offset,
                _ => panic!("expected video"),
            })
            .collect();
        assert_eq!(offsets[0], 5.0); // base offset
        assert_eq!(offsets[1], 5.0 + 2.0 * 1.0); // + first segment's media span
    }

    #[test]
    fn rate_tween_without_keyframes_still_rejected() {
        let mut c = rate_ramp_clip(vec![]);
        c.animations = vec![Anim {
            property: AnimProperty::Rate,
            from: 1.0,
            to: 2.0,
            start: 0.0,
            end: 2.0,
            easing: Easing::Linear,
            keyframes: vec![],
        }];
        assert!(c.validate(&BTreeMap::new()).is_err());
    }

    #[test]
    fn rate_keyframes_out_of_range_rejected() {
        let c = rate_ramp_clip(vec![
            Keyframe { t: 0.0, value: 0.05, easing: Easing::Linear },
            Keyframe { t: 2.0, value: 2.0, easing: Easing::Linear },
        ]);
        assert!(c.validate(&BTreeMap::new()).is_err());
    }

    #[test]
    fn valid_rate_keyframes_pass_clip_validation() {
        let c = rate_ramp_clip(vec![
            Keyframe { t: 0.0, value: 1.0, easing: Easing::Linear },
            Keyframe { t: 2.0, value: 2.0, easing: Easing::Linear },
        ]);
        assert!(c.validate(&BTreeMap::new()).is_ok());
    }

    #[test]
    fn remove_clip_removes_everywhere() {
        let mut p = demo();
        remove_clip(&mut p, "wm-text");
        assert!(find_clip(&p, "wm-text").is_none());
        assert!(p.validate().is_ok());
    }

    #[test]
    fn transitions_overlap_scene_offsets() {
        let mut p = demo();
        p.scenes[1].transition = Some(Transition { kind: TransitionKind::Crossfade, duration: 1.0 });
        assert_eq!(p.scene_offset(1), 2.0); // pulled 1s into scene 1
        assert_eq!(p.duration(), 6.0); // 3 + 4 - 1
        assert!(p.validate().is_ok());
        p.scenes[1].transition = Some(Transition { kind: TransitionKind::Crossfade, duration: 5.0 });
        assert!(p.validate().is_err()); // longer than the scene itself
    }

    #[test]
    fn save_as_def_normalizes_and_validates() {
        let mut p = demo();
        save_as_def(
            &mut p,
            &["intro-title".into(), "wm-text".into()],
            "my-template",
        )
        .unwrap();
        let def = &p.defs["my-template"];
        assert_eq!(def.layers.len(), 2);
        // earliest start normalized to 0 (intro-title 0.4, wm-text 0.5)
        assert_eq!(def.layers.iter().map(|c| c.start).fold(f64::INFINITY, f64::min), 0.0);
        assert!(p.validate().is_ok());
        // duplicate name refused
        assert!(save_as_def(&mut p, &["intro-bg".into()], "my-template").is_err());
        // compref content refused
        assert!(save_as_def(&mut p, &["media-lower-third".into()], "t2").is_err());
    }

    #[test]
    fn move_clip_between_lanes() {
        let mut p = demo();
        // wm-text lives on the overlay (lane 2: 2 scene slots + overlay 0).
        // Move it into scene layer slot 0 at abs 4.0 (scene-media, rel 1.0).
        move_clip_to_lane(&mut p, "wm-text", 0, 4.0).unwrap();
        let scene = p.scenes.iter().find(|s| s.id == "scene-media").unwrap();
        let clip = scene.layers.iter().find(|c| c.id == "wm-text").unwrap();
        assert!((clip.start - 1.0).abs() < 1e-9);
        assert!(p.overlays.iter().all(|t| t.clips.iter().all(|c| c.id != "wm-text")));

        // And back out to the overlay track, absolute time preserved.
        let max_layers = p.scenes.iter().map(|s| s.layers.len()).max().unwrap();
        move_clip_to_lane(&mut p, "wm-text", max_layers, 2.5).unwrap();
        let clip = p.overlays[0].clips.iter().find(|c| c.id == "wm-text").unwrap();
        assert_eq!(clip.start, 2.5);
        assert!(p.validate().is_ok());
    }

    #[test]
    fn document_round_trips_exactly() {
        let mut p = demo();
        // Exercise every optional surface so serialization gaps surface.
        p.library.push("assets/ball.mp4".into());
        p.overlays[0].muted = true;
        p.overlays[0].hidden = true;
        if let Some(c) = find_clip_mut(&mut p, "intro-title") {
            if let Element::Text { align, outline, shadow, .. } = &mut c.element {
                *align = Some(TextAlign::Right);
                *outline = Some("#102030".into());
                *shadow = true;
            }
            c.effects.push(Effect::ChromaKey {
                color: "#00ff00".into(), angle: 30.0, noise: 4.0,
            });
            c.effects.push(Effect::Eq { low: -6.0, mid: 0.0, high: 3.0 });
            c.animations.push(Anim {
                property: AnimProperty::Volume,
                from: 0.0, to: 0.0, start: 0.0, end: 0.0,
                easing: Easing::Linear,
                keyframes: vec![
                    Keyframe { t: 0.0, value: 1.0, easing: Easing::Linear },
                    Keyframe { t: 1.0, value: 0.2, easing: Easing::EaseOut },
                ],
            });
        }
        let json = p.to_json();
        let back = Project::from_json(&json).expect("round trip parses");
        assert_eq!(json, back.to_json(), "serialize -> parse -> serialize must be stable");
    }

    #[test]
    fn validation_rejects_bad_documents() {
        // Duplicate ids.
        let mut p = demo();
        let dup = p.scenes[0].layers[0].clone();
        p.scenes[0].layers.push(dup);
        assert!(p.validate().is_err(), "duplicate ids must fail");
        // Bad transition duration.
        let mut p = demo();
        if let Some(t) = &mut p.scenes[1].transition {
            t.duration = -1.0;
        }
        assert!(p.validate().is_err() || p.scenes[1].transition.is_none());
        // Unknown compref.
        let mut p = demo();
        p.scenes[0].layers[0].element =
            Element::CompRef { r#ref: "missing".into(), args: Default::default() };
        assert!(p.validate().is_err(), "unknown def must fail");
        // Out-of-range effect.
        let mut p = demo();
        p.scenes[0].layers[0].effects.push(Effect::Eq { low: -99.0, mid: 0.0, high: 0.0 });
        assert!(p.validate().is_err(), "eq out of range must fail");
        // Out-of-range chromakey.
        let mut p = demo();
        p.scenes[0].layers[0].effects.push(Effect::ChromaKey {
            color: "#00ff00".into(), angle: 0.5, noise: 0.0,
        });
        assert!(p.validate().is_err(), "chromakey angle out of range must fail");
    }

    /// The canvas size reaches every frame and every mask raster, so a
    /// project must not name one that no machine can hold.
    #[test]
    fn validation_bounds_the_canvas() {
        let mut p = demo();
        let max = MAX_SIDE as i32;
        (p.meta.width, p.meta.height) = (max, max);
        assert!(p.validate().is_ok(), "an 8K canvas must still open");
        for (w, h) in [(max + 1, 720), (1280, max + 1), (i32::MAX, i32::MAX)] {
            let mut p = demo();
            (p.meta.width, p.meta.height) = (w, h);
            let err = p.validate().expect_err("an oversized canvas must fail").to_string();
            assert!(err.contains("at most 8192"), "unexpected message: {err}");
        }
        let json = demo().to_json().replacen("\"width\": 1280", "\"width\": 2147483647", 1);
        assert_ne!(json, demo().to_json(), "the demo project's width changed; update this test");
        assert!(Project::from_json(&json).is_err(), "from_json must refuse it too");
    }

    #[test]
    fn split_rejects_edges_and_unknown() {
        let mut p = demo();
        assert!(split_clip(&mut p, "nope", 1.0).is_err());
        // At the very start of the clip: rejected.
        assert!(split_clip(&mut p, "media-ball", 3.0).is_err());
    }

    #[test]
    fn grow_scene_for_clip_expands_but_never_shrinks() {
        let mut p = demo();
        // media-ball: scene-media (duration 4.0), start 0, duration 4.
        if let Some(c) = find_clip_mut(&mut p, "media-ball") {
            c.start = 6.0;
            c.duration = 5.0;
        }
        grow_scene_for_clip(&mut p, "media-ball");
        assert!((p.scenes[1].duration - 11.0).abs() < 1e-6);
        // Shrinking the clip back doesn't shrink the scene.
        if let Some(c) = find_clip_mut(&mut p, "media-ball") {
            c.duration = 1.0;
        }
        grow_scene_for_clip(&mut p, "media-ball");
        assert!((p.scenes[1].duration - 11.0).abs() < 1e-6);
    }

    #[test]
    fn ripple_delete_closes_gaps() {
        let mut p = demo();
        p.overlays[0].clips.push(Clip {
            id: "late".into(), start: 6.0, duration: 1.0,
            element: Element::Text { text: "x".into(), font: default_font(), color: default_color(), align: None, outline: None, shadow: false },
            transform: Default::default(), animations: vec![], effects: vec![],
        });
        let first = p.overlays[0].clips[0].clone();
        ripple_delete(&mut p, &first.id).unwrap();
        let late = find_clip(&p, "late").unwrap();
        assert!((late.start - (6.0 - first.duration)).abs() < 1e-6);
        let before = p.scenes[1].duration;
        ripple_delete(&mut p, "media-ball").unwrap();
        assert!(p.scenes[1].duration <= before);
        assert!(p.validate().is_ok());
    }

    #[test]
    fn split_clip_divides_media_and_animations() {
        let mut p = demo();
        if let Some(c) = find_clip_mut(&mut p, "media-ball") {
            c.animations.push(Anim {
                property: AnimProperty::Opacity,
                from: 0.0, to: 1.0, start: 0.0, end: 4.0,
                easing: Easing::Linear, keyframes: vec![],
            });
        }
        let new_id = split_clip(&mut p, "media-ball", 5.0).unwrap();
        let left = find_clip(&p, "media-ball").unwrap();
        let right = find_clip(&p, &new_id).unwrap();
        assert!((left.duration - 2.0).abs() < 1e-6);
        assert!((right.start - 2.0).abs() < 1e-6);
        assert!((right.duration - 2.0).abs() < 1e-6);
        if let Element::Video { offset, .. } = &right.element {
            assert!((offset - 2.0).abs() < 1e-6);
        } else {
            panic!("right half should stay a video clip");
        }
        assert!((left.animations[0].to - 0.5).abs() < 1e-6);
        assert!((right.animations[0].from - 0.5).abs() < 1e-6);
        assert!((right.animations[0].end - 2.0).abs() < 1e-6);
        assert!(p.validate().is_ok());
        assert!(split_clip(&mut p, &new_id, 30.0).is_err());
    }

    #[test]
    fn nested_defs_expand_and_cycles_fail() {
        let mut p = demo();
        p.defs.insert("inner".into(), CompDef {
            params: vec!["msg".into()],
            layers: vec![Clip {
                id: "in-t".into(), start: 0.0, duration: 0.0,
                element: Element::Text {
                    text: "{msg}".into(), font: default_font(), color: default_color(),
                    align: None, outline: None, shadow: false,
                },
                transform: Default::default(), animations: vec![], effects: vec![],
            }],
        });
        p.defs.insert("outer".into(), CompDef {
            params: vec!["msg".into()],
            layers: vec![Clip {
                id: "out-ref".into(), start: 0.0, duration: 0.0,
                element: Element::CompRef {
                    r#ref: "inner".into(),
                    args: [("msg".to_string(), "{msg}".to_string())].into(),
                },
                transform: Default::default(), animations: vec![], effects: vec![],
            }],
        });
        assert!(p.validate().is_ok());
        // introduce a cycle inner -> outer
        p.defs.get_mut("inner").unwrap().layers[0].element = Element::CompRef {
            r#ref: "outer".into(), args: Default::default(),
        };
        assert!(p.validate().is_err());
    }

    fn test_clip(id: &str) -> Clip {
        Clip {
            id: id.into(), start: 0.0, duration: 1.0, element: Element::Test {},
            transform: Default::default(), animations: vec![], effects: vec![],
        }
    }

    fn ref_clip(id: &str, def: &str) -> Clip {
        Clip {
            element: Element::CompRef { r#ref: def.into(), args: Default::default() },
            ..test_clip(id)
        }
    }

    /// The demo project plus defs `d000`..: each holds `refs` references to
    /// the next one, and the last holds one ordinary clip.
    fn nested(levels: usize, refs: usize) -> Project {
        let mut p = demo();
        for level in 0..levels {
            let layers = if level + 1 == levels {
                vec![test_clip("leaf")]
            } else {
                let next = format!("d{:03}", level + 1);
                (0..refs).map(|i| ref_clip(&format!("r{i}"), &next)).collect()
            };
            p.defs.insert(format!("d{level:03}"), CompDef { params: vec![], layers });
        }
        p
    }

    /// Cost rows for nested defs: what a project file may ask validation
    /// to do, and how long validation may take to answer.
    ///
    /// With two references per level, the paths through the defs double
    /// with each level. A check that walks every path needs seconds for 20
    /// levels and never ends for 40. Each def must be read once.
    #[test]
    fn nested_defs_cost_stays_in_proportion_to_the_project() {
        let budget = std::time::Duration::from_millis(500);
        // (levels, references per level, valid?)
        let rows = [
            (20, 2, true),
            (MAX_DEF_DEPTH, 2, true),
            (MAX_DEF_DEPTH, 1, true),
            (MAX_DEF_DEPTH + 1, 1, false),
            (5000, 1, false),
        ];
        for (levels, refs, valid) in rows {
            let p = nested(levels, refs);
            let started = std::time::Instant::now();
            let result = p.validate();
            let took = started.elapsed();
            assert!(took < budget, "{levels} levels x {refs} references took {took:?}");
            match result {
                Ok(()) => assert!(valid, "{levels} levels x {refs} references must fail"),
                Err(e) => {
                    assert!(!valid, "{levels} levels x {refs} references must open: {e}");
                    let wanted = format!("{levels} levels deep, at most {MAX_DEF_DEPTH}");
                    assert!(e.to_string().contains(&wanted), "unexpected message: {e}");
                }
            }
        }
    }

    /// Defs that nobody uses cost nothing to compile. A `compref` clip in a
    /// scene or an overlay track costs every clip that it expands to.
    #[test]
    fn validation_bounds_the_clips_that_comprefs_expand_to() {
        // The demo project uses a def of its own; drop those clips so that
        // the count below is exact.
        let mut p = demo();
        let is_ref = |c: &Clip| matches!(c.element, Element::CompRef { .. });
        p.scenes.iter_mut().for_each(|scene| scene.layers.retain(|c| !is_ref(c)));
        p.overlays.iter_mut().for_each(|track| track.clips.retain(|c| !is_ref(c)));
        // One use of `wide` expands to 100 references and 100 x 99 clips.
        let leaves = (0..99).map(|i| test_clip(&format!("l{i}"))).collect();
        p.defs.insert("leaf".into(), CompDef { params: vec![], layers: leaves });
        let wide = (0..100).map(|i| ref_clip(&format!("w{i}"), "leaf")).collect();
        p.defs.insert("wide".into(), CompDef { params: vec![], layers: wide });
        let per_use = 100 + 100 * 99;
        let fits = MAX_EXPANDED_CLIPS / per_use;
        assert_eq!(fits * per_use, MAX_EXPANDED_CLIPS, "the uses must reach the limit exactly");
        for i in 0..fits {
            p.scenes[0].layers.push(ref_clip(&format!("use-{i}"), "wide"));
        }
        assert!(p.validate().is_ok(), "{fits} uses reach the limit and still open");
        // One clip more, from a use in an overlay track, passes the limit.
        p.defs.insert("single".into(), CompDef { params: vec![], layers: vec![test_clip("one")] });
        p.overlays[0].clips.push(ref_clip("use-over", "single"));
        let err = p.validate().expect_err("one clip past the limit must fail").to_string();
        assert!(err.contains("more than 100000 clips"), "unexpected message: {err}");

        // 32 levels of two references are 2^32 clips for one use.
        let mut p = nested(MAX_DEF_DEPTH, 2);
        p.scenes[0].layers.push(ref_clip("use", "d000"));
        assert!(p.validate().is_err(), "one use of a doubling def must fail");
        assert!(Project::from_json(&p.to_json()).is_err(), "from_json must refuse it too");
    }

    /// A def that two defs share is not a cycle, and a cycle behind a
    /// shared def is still found and named.
    #[test]
    fn shared_defs_are_not_cycles() {
        let mut p = demo();
        for (name, targets) in [("a", vec!["b", "c"]), ("b", vec!["d"]), ("c", vec!["d"])] {
            let layers = targets.iter().map(|t| ref_clip(&format!("to-{t}"), t)).collect();
            p.defs.insert(name.into(), CompDef { params: vec![], layers });
        }
        p.defs.insert("d".into(), CompDef { params: vec![], layers: vec![test_clip("leaf")] });
        assert!(p.validate().is_ok(), "a -> b -> d and a -> c -> d share d");

        p.defs.get_mut("d").unwrap().layers.push(ref_clip("back", "c"));
        let err = p.validate().expect_err("d -> c -> d is a cycle").to_string();
        assert!(err.starts_with("def cycle: a -> "), "unexpected message: {err}");
        assert!(err.contains("c -> d") || err.contains("d -> c"), "unexpected message: {err}");
    }

    #[test]
    fn effects_and_volume_anim_validate() {
        let mut p = demo();
        if let Some(c) = find_clip_mut(&mut p, "media-ball") {
            c.effects.push(Effect::Blur { amount: 4.0 });
            c.effects.push(Effect::Color {
                brightness: 0.1, contrast: 1.1, saturation: 0.8, hue: 0.0,
            });
            c.animations.push(Anim {
                property: AnimProperty::Volume,
                from: 1.0, to: 0.0, start: 2.0, end: 3.0,
                easing: Easing::EaseOut, keyframes: vec![],
            });
        }
        assert!(p.validate().is_ok());
        if let Some(c) = find_clip_mut(&mut p, "media-ball") {
            c.effects.push(Effect::Blur { amount: 99.0 });
        }
        assert!(p.validate().is_err());
    }

    #[test]
    fn keyframe_animations_validate() {
        let mut p = demo();
        if let Some(c) = find_clip_mut(&mut p, "intro-title") {
            c.animations.push(Anim {
                property: AnimProperty::Y,
                from: 0.0, to: 0.0, start: 0.0, end: 0.0,
                easing: Easing::Linear,
                keyframes: vec![
                    Keyframe { t: 0.0, value: 700.0, easing: Easing::Linear },
                    Keyframe { t: 1.0, value: 300.0, easing: Easing::EaseOut },
                    Keyframe { t: 2.0, value: 320.0, easing: Easing::EaseInOut },
                ],
            });
        }
        assert!(p.validate().is_ok());
        // out-of-order keyframes rejected
        if let Some(c) = find_clip_mut(&mut p, "intro-title") {
            c.animations.last_mut().unwrap().keyframes[2].t = 0.5;
        }
        assert!(p.validate().is_err());
    }

    #[test]
    fn parse_color_handles_rgb_and_argb() {
        assert_eq!(parse_color("#ffffff"), 0xffffffff);
        assert_eq!(parse_color("#80ffffff"), 0x80ffffff);
    }

    #[test]
    fn effective_duration_table() {
        let mut clip = Clip {
            id: "test".into(),
            start: 0.0,
            duration: 0.0,
            element: Element::Text {
                text: "hi".into(),
                font: default_font(),
                color: default_color(),
                align: None,
                outline: None,
                shadow: false,
            },
            transform: Default::default(),
            animations: Vec::new(),
            effects: Vec::new(),
        };
        let scene = Scene {
            id: "scene-1".into(),
            name: String::new(),
            duration: 5.0,
            layers: Vec::new(),
            transition: None,
        };

        // (0.0, scene 5.0, start 0) → 5.0
        assert_eq!(effective_duration(&clip, Some(&scene)), 5.0);

        // (0.0, start 2.5) → 2.5
        clip.start = 2.5;
        assert_eq!(effective_duration(&clip, Some(&scene)), 2.5);

        // (2.5 explicit) → 2.5
        clip.duration = 2.5;
        assert_eq!(effective_duration(&clip, Some(&scene)), 2.5);

        // (0.0, start 4.95) → 0.1 (the .max(0.1) clamp)
        clip.duration = 0.0;
        clip.start = 4.95;
        assert!((effective_duration(&clip, Some(&scene)) - 0.1).abs() < 1e-6);

        // overlay clip → raw value
        clip.duration = 0.0;
        clip.start = 0.0;
        assert_eq!(effective_duration(&clip, None), 0.0);
    }

    fn audio_clip(id: &str, start: f64, duration: f64, rate: f64) -> Clip {
        Clip {
            id: id.into(),
            start,
            duration,
            element: Element::Audio { src: "assets/a.wav".into(), offset: 0.0, volume: 1.0, rate },
            transform: Default::default(),
            animations: vec![],
            effects: vec![],
        }
    }

    #[test]
    fn lane_count_is_scene_layer_slots_plus_overlay_tracks() {
        let mut p = demo();
        // Two scenes with two layers each, plus one overlay track.
        assert_eq!(lane_count(&p), 3);
        p.overlays.clear();
        assert_eq!(lane_count(&p), 2);
        p.scenes.clear();
        assert_eq!(lane_count(&p), 0);
    }

    #[test]
    fn move_clip_to_lane_rejects_out_of_range_lane_and_unknown_clip() {
        let mut p = demo();
        let before = p.to_json();
        let err = move_clip_to_lane(&mut p, "wm-text", 3, 1.0).unwrap_err();
        assert!(err.to_string().contains("lane 3 out of range"), "{err}");
        let err = move_clip_to_lane(&mut p, "nope", 0, 1.0).unwrap_err();
        assert!(err.to_string().contains("not found"), "{err}");
        // A refused move must leave the document untouched.
        assert_eq!(p.to_json(), before);
    }

    #[test]
    fn move_clip_to_lane_clamps_into_the_scene_and_at_zero() {
        let mut p = demo();
        // abs 100 is past every scene: the last scene (scene-media, abs 3.0,
        // duration 4.0) takes it, clamped 0.1s inside its end.
        move_clip_to_lane(&mut p, "wm-text", 0, 100.0).unwrap();
        let clip = find_clip(&p, "wm-text").unwrap();
        assert!((clip.start - 3.9).abs() < 1e-9, "start {}", clip.start);
        // The move gave scene-media a third layer, so the overlay track is
        // now lane 3. A negative time is clamped to 0.
        move_clip_to_lane(&mut p, "wm-text", 3, -4.0).unwrap();
        assert_eq!(p.overlays[0].clips.last().unwrap().id, "wm-text");
        assert_eq!(find_clip(&p, "wm-text").unwrap().start, 0.0);
    }

    #[test]
    fn move_clip_to_lane_pads_the_missing_slots_below_the_target() {
        let mut p = demo();
        // Empty scene-intro so lane 1 has no slot 0 beneath it there.
        remove_clip(&mut p, "intro-title");
        remove_clip(&mut p, "intro-bg");
        move_clip_to_lane(&mut p, "wm-text", 1, 1.0).unwrap();
        let ids: Vec<&str> = p.scenes[0].layers.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["wm-text-slotpad-0", "wm-text"]);
        // The pad is invisible filler, not content.
        assert_eq!(p.scenes[0].layers[0].transform.opacity, 0.0);
        assert!((p.scenes[0].layers[1].start - 1.0).abs() < 1e-9);
    }

    #[test]
    fn ripple_delete_unknown_clip_errors() {
        let mut p = demo();
        let err = ripple_delete(&mut p, "nope").unwrap_err();
        assert!(err.to_string().contains("no clip"), "{err}");
    }

    #[test]
    fn ripple_delete_of_an_open_ended_scene_clip_shrinks_to_remaining_content() {
        let mut p = demo();
        // intro-bg has duration 0 ("until the scene ends"), start 0: it spans
        // the whole 3.0s scene, but intro-title still ends at 2.8.
        ripple_delete(&mut p, "intro-bg").unwrap();
        assert!((p.scenes[0].duration - 2.8).abs() < 1e-9, "{}", p.scenes[0].duration);
        assert!(find_clip(&p, "intro-bg").is_none());
        assert!(p.validate().is_ok());
    }

    #[test]
    fn detach_audio_refuses_non_video_and_unknown_clips() {
        let mut p = demo();
        assert!(detach_audio(&mut p, "intro-title").is_none());
        assert!(detach_audio(&mut p, "nope").is_none());
        assert!(p.overlays.iter().all(|t| t.id != "detached-audio"));
    }

    #[test]
    fn detach_audio_of_an_overlay_clip_keeps_its_absolute_start() {
        let mut p = demo();
        p.overlays[0].clips.push(Clip {
            id: "ov-video".into(),
            start: 1.5,
            duration: 2.0,
            element: Element::Video { src: "assets/ball.mp4".into(), offset: 0.5, volume: 0.8, rate: 1.0 },
            transform: Default::default(),
            animations: vec![],
            effects: vec![],
        });
        let id = detach_audio(&mut p, "ov-video").unwrap();
        let audio = find_clip(&p, &id).unwrap();
        assert_eq!(audio.start, 1.5);
        match &audio.element {
            Element::Audio { offset, volume, .. } => {
                assert_eq!(*offset, 0.5);
                assert_eq!(*volume, 0.8);
            }
            _ => panic!("expected an audio clip"),
        }
        // A second detach reuses the existing track instead of adding another.
        let before = p.overlays.len();
        detach_audio(&mut p, "media-ball").unwrap();
        assert_eq!(p.overlays.len(), before);
        assert_eq!(p.overlays.iter().filter(|t| t.id == "detached-audio").count(), 1);
        assert!(p.validate().is_ok());
    }

    #[test]
    fn save_as_def_rejects_empty_name_and_unmatched_selection() {
        let mut p = demo();
        let err = save_as_def(&mut p, &["intro-bg".into()], "").unwrap_err();
        assert!(err.to_string().contains("must not be empty"), "{err}");
        let err = save_as_def(&mut p, &["nope".into()], "t").unwrap_err();
        assert!(err.to_string().contains("no clips selected"), "{err}");
        let err = save_as_def(&mut p, &[], "t").unwrap_err();
        assert!(err.to_string().contains("no clips selected"), "{err}");
        assert!(!p.defs.contains_key("t"));
    }

    #[test]
    fn remove_silence_rejects_unknown_non_media_and_rate_changed_clips() {
        let mut p = demo();
        let err = remove_silence(&mut p, "nope", &[(0.0, 1.0)]).unwrap_err();
        assert!(err.to_string().contains("no clip"), "{err}");
        let err = remove_silence(&mut p, "intro-title", &[(0.0, 1.0)]).unwrap_err();
        assert!(err.to_string().contains("not video/audio"), "{err}");
        p.overlays[0].clips.push(audio_clip("fast", 0.0, 4.0, 2.0));
        let err = remove_silence(&mut p, "fast", &[(0.0, 1.0)]).unwrap_err();
        assert!(err.to_string().contains("rate 1.0"), "{err}");
    }

    #[test]
    fn remove_silence_on_an_overlay_clip_ripples_the_track() {
        let mut p = demo();
        p.overlays[0].clips.clear();
        p.overlays[0].clips.push(audio_clip("voice", 0.0, 6.0, 1.0));
        p.overlays[0].clips.push(audio_clip("after", 6.0, 1.0, 1.0));
        let n = remove_silence(&mut p, "voice", &[(1.0, 2.0)]).unwrap();
        assert_eq!(n, 1);
        // 1s gone from "voice" and everything later on the track shifts left.
        assert_eq!(find_clip(&p, "voice").unwrap().duration, 1.0);
        assert_eq!(find_clip(&p, "voice-2-2").unwrap().duration, 4.0);
        assert_eq!(find_clip(&p, "voice-2-2").unwrap().start, 1.0);
        assert_eq!(find_clip(&p, "after").unwrap().start, 5.0);
        assert!(p.validate().is_ok());
    }

    #[test]
    fn remove_silence_handles_several_ranges_and_skips_clip_edges() {
        let mut p = demo();
        p.overlays[0].clips.clear();
        p.overlays[0].clips.push(audio_clip("voice", 0.0, 10.0, 1.0));
        // Unsorted input; (0.0, 0.5) sits on the clip's first edge, which
        // split_clip refuses, so it is skipped rather than aborting the batch.
        let n = remove_silence(&mut p, "voice", &[(6.0, 7.0), (0.0, 0.5), (2.0, 3.0)]).unwrap();
        assert_eq!(n, 2);
        let total: f64 = p.overlays[0].clips.iter().map(|c| c.duration).sum();
        assert!((total - 8.0).abs() < 1e-9, "total {total}");
        assert!(p.validate().is_ok());
    }

    #[test]
    fn split_clip_of_an_open_ended_clip_uses_the_scene_remainder() {
        let mut p = demo();
        // intro-bg: duration 0, start 0, scene 3.0s.
        let new_id = split_clip(&mut p, "intro-bg", 1.0).unwrap();
        assert!((find_clip(&p, "intro-bg").unwrap().duration - 1.0).abs() < 1e-9);
        let right = find_clip(&p, &new_id).unwrap();
        assert!((right.start - 1.0).abs() < 1e-9);
        assert!((right.duration - 2.0).abs() < 1e-9);
        // Ids do not collide when splitting repeatedly.
        let again = split_clip(&mut p, "intro-bg-2", 2.0).unwrap();
        assert_eq!(new_id, "intro-bg-2");
        assert_eq!(again, "intro-bg-2-2");
    }

    #[test]
    fn split_clip_divides_keyframe_animations_at_the_cut() {
        let mut p = demo();
        let kf = |t: f64, value: f64| Keyframe { t, value, easing: Easing::Linear };
        if let Some(c) = find_clip_mut(&mut p, "media-ball") {
            c.animations.push(Anim {
                property: AnimProperty::Y,
                from: 0.0, to: 0.0, start: 0.0, end: 0.0,
                easing: Easing::Linear,
                keyframes: vec![kf(0.0, 10.0), kf(1.0, 20.0), kf(1.5, 30.0), kf(2.0, 40.0)],
            });
            // A keyframed anim with too few points on one side is dropped there.
            c.animations.push(Anim {
                property: AnimProperty::X,
                from: 0.0, to: 0.0, start: 0.0, end: 0.0,
                easing: Easing::Linear,
                keyframes: vec![kf(0.0, 1.0), kf(2.0, 2.0)],
            });
        }
        // media-ball: start 0 in scene-media (abs 3.0) -> a cut at abs 4.0 is
        // rel 1.0 exactly, on the second keyframe, which both halves keep.
        let new_id = split_clip(&mut p, "media-ball", 4.0).unwrap();
        let left = find_clip(&p, "media-ball").unwrap();
        let right = find_clip(&p, &new_id).unwrap();
        let keyed = |c: &Clip| -> Vec<Keyframe> {
            c.animations.iter().find(|a| !a.keyframes.is_empty()).map(|a| a.keyframes.clone()).unwrap_or_default()
        };
        let left_y: Vec<f64> = keyed(left).iter().map(|k| k.t).collect();
        assert_eq!(left_y, [0.0, 1.0]);
        let right_y: Vec<(f64, f64)> = keyed(right).iter().map(|k| (k.t, k.value)).collect();
        assert_eq!(right_y, [(0.0, 20.0), (0.5, 30.0), (1.0, 40.0)]);
        // The two-point X anim has only (0.0) left of the cut and (2.0) right:
        // neither side keeps two points, so both halves drop it.
        assert!(left.animations.iter().all(|a| a.property != AnimProperty::X));
        assert!(right.animations.iter().all(|a| a.property != AnimProperty::X));
    }

    #[test]
    fn split_clip_drops_tweens_that_lie_wholly_on_the_other_side() {
        let mut p = demo();
        let tween = |start: f64, end: f64| Anim {
            property: AnimProperty::Opacity,
            from: 0.0, to: 1.0, start, end,
            easing: Easing::Linear,
            keyframes: vec![],
        };
        if let Some(c) = find_clip_mut(&mut p, "media-ball") {
            // media-ball: 4s long, scene-media at abs 3.0 -> cut at rel 2.0.
            c.animations = vec![tween(0.0, 1.0), tween(3.0, 4.0)];
        }
        let new_id = split_clip(&mut p, "media-ball", 5.0).unwrap();
        let left = find_clip(&p, "media-ball").unwrap();
        let right = find_clip(&p, &new_id).unwrap();
        assert_eq!(left.animations.len(), 1);
        assert_eq!(left.animations[0].end, 1.0);
        assert_eq!(right.animations.len(), 1);
        assert_eq!((right.animations[0].start, right.animations[0].end), (1.0, 2.0));
    }
}
