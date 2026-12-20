#![no_main]
use dualcut_engine::document::Project;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    let Ok(project) = Project::from_json(text) else { return };
    let _ = project.validate();
    let _ = project.duration();
    let json = project.to_json();
    Project::from_json(&json).expect("a parsed project must survive to_json/from_json");
});
