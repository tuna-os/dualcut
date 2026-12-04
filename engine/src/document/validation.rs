//! Project and clip invariant validation.
use anyhow::{bail, Result};
use std::collections::BTreeMap;
use super::{
    AnimProperty, Clip, CompDef, Effect, Element, Project, MAX_DEF_DEPTH, MAX_EXPANDED_CLIPS,
    MAX_SIDE,
};
impl Project {
    pub fn validate(&self) -> Result<()> {
        if self.meta.width <= 0 || self.meta.height <= 0 || self.meta.fps <= 0 {
            bail!("meta.width/height/fps must be positive");
        }
        if self.meta.width > MAX_SIDE as i32 || self.meta.height > MAX_SIDE as i32 {
            bail!("meta.width/height must be at most {MAX_SIDE}");
        }
        let mut ids = std::collections::HashSet::new();
        let mut check = |id: &str, what: &str| -> Result<()> {
            if id.is_empty() {
                bail!("every {what} needs a non-empty id");
            }
            if !ids.insert(id.to_string()) {
                bail!("duplicate id {id:?}");
            }
            Ok(())
        };
        for scene in &self.scenes {
            check(&scene.id, "scene")?;
            if scene.duration <= 0.0 {
                bail!("scene {:?}: duration must be > 0", scene.id);
            }
            if let Some(t) = &scene.transition
                && (t.duration <= 0.0 || t.duration >= scene.duration) {
                    bail!("scene {:?}: transition duration must be > 0 and < scene duration", scene.id);
                }
            for clip in &scene.layers {
                check(&clip.id, "clip")?;
                clip.validate(&self.defs)?;
            }
        }
        for track in &self.overlays {
            check(&track.id, "overlay track")?;
            for clip in &track.clips {
                check(&clip.id, "clip")?;
                clip.validate(&self.defs)?;
            }
        }
        for def in self.defs.values() {
            for clip in &def.layers {
                clip.validate(&self.defs)?;
            }
        }
        // Defs may nest, but reference cycles would expand forever, and
        // deep or wide nesting expands to more clips than a machine holds.
        let costs = def_costs(&self.defs)?;
        if let Some((name, cost)) = costs.iter().find(|(_, c)| c.depth > MAX_DEF_DEPTH) {
            bail!("def {name:?}: defs nest {} levels deep, at most {MAX_DEF_DEPTH}", cost.depth);
        }
        let top_level = self
            .scenes
            .iter()
            .flat_map(|scene| &scene.layers)
            .chain(self.overlays.iter().flat_map(|track| &track.clips));
        let mut expanded = 0usize;
        for clip in top_level {
            if let Element::CompRef { r#ref, .. } = &clip.element {
                let clips = costs.get(r#ref.as_str()).map_or(0, |c| c.clips);
                expanded = expanded.saturating_add(clips);
            }
        }
        if expanded > MAX_EXPANDED_CLIPS {
            bail!("compref clips expand to more than {MAX_EXPANDED_CLIPS} clips");
        }
        Ok(())
    }
}

/// What one use of a def costs to compile.
#[derive(Clone, Copy)]
struct DefCost {
    /// Clips that one use expands to; clips of nested defs count each time
    /// their def is used. Saturates instead of wrapping.
    clips: usize,
    /// Levels of nesting: 1 for a def that holds no `compref`.
    depth: usize,
}

/// The cost of every def, or the error for a reference cycle.
///
/// A depth-first search that reads each def once: a def whose cost is known
/// is not walked again, however many defs refer to it. Walking every path
/// instead doubles the work with each level when a def holds two references.
/// The search keeps its own stack, so a long chain of defs cannot overflow
/// the call stack.
fn def_costs(defs: &BTreeMap<String, CompDef>) -> Result<BTreeMap<&str, DefCost>> {
    // `None` marks a def on the current path; `Some` holds a finished cost.
    let mut seen: BTreeMap<&str, Option<DefCost>> = BTreeMap::new();
    for start in defs.keys() {
        if seen.contains_key(start.as_str()) {
            continue;
        }
        seen.insert(start, None);
        // The path from `start`, with the layer to look at next in each def.
        let mut path: Vec<(&str, usize)> = vec![(start, 0)];
        while let Some(&(name, from)) = path.last() {
            let layers = &defs[name].layers;
            // The next reference to a def with no cost yet. Clip::validate
            // refuses a reference to a def that does not exist, so pass
            // over one here and leave that error to it.
            let mut rest = layers[from..].iter().enumerate();
            let unread = rest.find_map(|(i, clip)| match &clip.element {
                Element::CompRef { r#ref, .. }
                    if defs.contains_key(r#ref)
                        && !matches!(seen.get(r#ref.as_str()), Some(Some(_))) =>
                {
                    Some((from + i, r#ref.as_str()))
                }
                _ => None,
            });
            if let Some((at, target)) = unread {
                if seen.contains_key(target) {
                    let names: Vec<&str> = path.iter().map(|(n, _)| *n).collect();
                    bail!("def cycle: {} -> {:?}", names.join(" -> "), target);
                }
                path.last_mut().expect("path is not empty").1 = at + 1;
                seen.insert(target, None);
                path.push((target, 0));
                continue;
            }
            // Every def this one refers to has a cost now.
            let mut cost = DefCost { clips: 0, depth: 1 };
            for clip in layers {
                cost.clips = cost.clips.saturating_add(1);
                if let Element::CompRef { r#ref, .. } = &clip.element
                    && let Some(Some(inner)) = seen.get(r#ref.as_str())
                {
                    cost.clips = cost.clips.saturating_add(inner.clips);
                    cost.depth = cost.depth.max(inner.depth + 1);
                }
            }
            seen.insert(name, Some(cost));
            path.pop();
        }
    }
    Ok(seen.into_iter().filter_map(|(name, cost)| Some((name, cost?))).collect())
}

impl Clip {
    pub(super) fn validate(&self, defs: &BTreeMap<String, CompDef>) -> Result<()> {
        if self.start < 0.0 || self.duration < 0.0 {
            bail!("clip {:?}: start/duration must be >= 0", self.id);
        }
        for anim in &self.animations {
            if anim.keyframes.is_empty() {
                if anim.end <= anim.start {
                    bail!("clip {:?}: animation end must be > start", self.id);
                }
            } else {
                if anim.keyframes.len() < 2 {
                    bail!("clip {:?}: keyframe animations need at least 2 keyframes", self.id);
                }
                if anim.keyframes.windows(2).any(|w| w[1].t <= w[0].t) {
                    bail!("clip {:?}: keyframes must be in strictly increasing time order", self.id);
                }
            }
        }
        if let Element::Video { rate, .. } | Element::Audio { rate, .. } = &self.element
            && !(0.1..=10.0).contains(rate) {
                bail!("clip {:?}: rate must be 0.1-10", self.id);
            }
        for anim in self.animations.iter().filter(|a| a.property == AnimProperty::Rate) {
            // A plain tween (from/to) has no natural segment boundaries
            // for expand_rate_ramp (#40) to sample from -- only keyframed
            // rate curves are supported; tween-style throws here as
            // before, with a clearer pointer at the actual gap.
            if anim.keyframes.is_empty() {
                bail!(
                    "clip {:?}: rate animation needs keyframes (a plain tween has no segment \
                     boundaries to expand into static-rate clips); use a constant rate or \
                     keyframes",
                    self.id
                );
            }
            if anim.keyframes.iter().any(|k| !(0.1..=10.0).contains(&k.value)) {
                bail!("clip {:?}: rate keyframe values must be 0.1-10", self.id);
            }
        }
        for effect in &self.effects {
            match effect {
                Effect::Blur { amount } => {
                    if !(0.0..=50.0).contains(amount) {
                        bail!("clip {:?}: blur amount must be 0-50", self.id);
                    }
                }
                Effect::ChromaKey { angle, noise, .. } => {
                    if !(1.0..=90.0).contains(angle) || !(0.0..=64.0).contains(noise) {
                        bail!("clip {:?}: chromakey angle 1-90, noise 0-64", self.id);
                    }
                }
                Effect::Crop { left, right, top, bottom } => {
                    if [left, right, top, bottom].iter().any(|v| **v < 0) {
                        bail!("clip {:?}: crop values must be >= 0", self.id);
                    }
                }
                Effect::Eq { low, mid, high } => {
                    if [low, mid, high].iter().any(|v| !(-24.0..=12.0).contains(*v)) {
                        bail!("clip {:?}: eq bands are -24..12 dB", self.id);
                    }
                }
                Effect::Compressor { threshold, ratio } => {
                    if !(0.0..=1.0).contains(threshold) || !(1.0..=4.0).contains(ratio) {
                        bail!("clip {:?}: compressor threshold 0-1, ratio 1-4", self.id);
                    }
                }
                Effect::Denoise { level } => {
                    if *level > 3 {
                        bail!("clip {:?}: denoise level must be 0-3", self.id);
                    }
                }
                Effect::Color { brightness, contrast, saturation, hue } => {
                    if !(-1.0..=1.0).contains(brightness)
                        || !(0.0..=2.0).contains(contrast)
                        || !(0.0..=2.0).contains(saturation)
                        || !(-1.0..=1.0).contains(hue)
                    {
                        bail!(
                            "clip {:?}: color ranges are brightness/hue -1..1, contrast/saturation 0..2",
                            self.id
                        );
                    }
                }
                Effect::Mask { feather, .. } => {
                    if !(0.0..=50.0).contains(feather) {
                        bail!("clip {:?}: mask feather must be 0-50", self.id);
                    }
                }
            }
        }
        if let Element::CompRef { r#ref, .. } = &self.element
            && !defs.contains_key(r#ref) {
                bail!("clip {:?} references unknown def {ref:?}", self.id);
            }
        Ok(())
    }
}
