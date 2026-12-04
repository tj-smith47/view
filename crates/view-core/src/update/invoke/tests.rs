#![cfg(test)]
#![allow(clippy::duplicated_attributes)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::model::Model;
use crate::msg::Msg;
use crate::update::update;

fn ai(model: &mut Model, verb: &str) {
    let _ = update(
        model,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: verb.to_string(),
        },
    );
}

fn trusted(model: Model) -> Model {
    let mut model = model.with_cwd("/local/cwd".into());
    model.ai_enabled = true;
    model.ai_trusted = true;
    model
}

/// The agent runs on this machine and works in this machine's folder, so a
/// remote session refuses it with a notice saying why, and opens nothing.
#[test]
fn the_agent_is_refused_in_a_remote_session_with_a_notice() {
    let mut m = trusted(Model::new().with_remote(Some("prod".to_string())));
    let before = m.engine.messages.entries.len();
    ai(&mut m, "open");
    assert!(!m.ai_panel_overlay_open());
    assert_eq!(m.engine.messages.entries.len(), before + 1);
    let entry = m.engine.messages.entries.last().expect("a notice");
    assert!(
        entry
            .content()
            .iter()
            .any(|(_, t)| t.contains("remote session")),
        "{:?}",
        entry.content()
    );

    let mut local = trusted(Model::new());
    ai(&mut local, "open");
    assert!(local.ai_panel_overlay_open());
}
