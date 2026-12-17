//! The Windows app tells from the files on disk whether a speech model is
//! downloaded (`app/src/speech_model.rs`): its catalog must name the same
//! folders, files and sizes as the brain's installer writes.

use skynet_brain::local_speech::MODELS;

#[test]
fn the_apps_catalog_matches_the_brains() {
    let app = include_str!("../../../app/src/speech_model.rs");
    for m in MODELS {
        assert!(app.contains(&format!("spec: \"{}\"", m.spec)), "{} missing in the app", m.spec);
        assert!(app.contains(&format!("folder: \"{}\"", m.folder)), "{} folder", m.spec);
        for (name, _, size, _) in m.files {
            assert!(app.contains(&format!("(\"{name}\", {size})")), "{} {name} {size}", m.spec);
        }
    }
}
