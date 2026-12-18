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

fn doctor(model: &mut Model, verb: &str) -> Vec<crate::msg::Effect> {
    update(
        model,
        Msg::FeatureInvoke {
            generation: None,
            feature: "doctor".to_string(),
            verb: verb.to_string(),
        },
    )
}

/// The report is built and shown by the binary from what the session
/// holds, so the core only asks for it: no overlay opens, nothing is
/// toasted and no effect leaves.
#[test]
fn view_doctor_asks_for_the_report_and_does_nothing_else() {
    for verb in ["open", ""] {
        let mut m = Model::new();
        let before = m.engine.messages.entries.len();
        let overlays = m.overlays().len();
        let effects = doctor(&mut m, verb);
        assert!(m.doctor_requested, "{verb:?}");
        assert!(effects.is_empty(), "{verb:?}: {effects:?}");
        assert_eq!(m.overlays().len(), overlays, "{verb:?}: no overlay opens");
        assert_eq!(
            m.engine.messages.entries.len(),
            before,
            "{verb:?}: no toast"
        );
    }
}

/// A section word belongs to the shell command, so the session names that
/// command and asks for no report.
#[test]
fn view_doctor_with_a_section_names_the_shell_command() {
    for section in crate::native::mappings::DOCTOR_SECTIONS {
        let mut m = Model::new();
        let before = m.engine.messages.entries.len();
        let _ = doctor(&mut m, section);
        assert!(!m.doctor_requested, "{section}");
        assert_eq!(m.engine.messages.entries.len(), before + 1, "{section}");
        let entry = m.engine.messages.entries.last().expect("a notice");
        let text: String = entry.content().iter().map(|(_, t)| t.as_str()).collect();
        assert!(
            text.contains(&format!("view doctor {section}")),
            "{section}: {text}"
        );
    }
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

/// A usage line names the word a form takes after its verb, and doctor's
/// names its sections.
#[test]
fn a_usage_line_names_the_words_each_form_takes() {
    use crate::native::mappings::feature_usage;
    let browser = feature_usage("browser");
    assert!(browser.contains("open ADDRESS"), "{browser}");
    let dvr = feature_usage("dvr");
    assert!(
        dvr.contains("export [PATH]") && dvr.contains("play PATH"),
        "{dvr}"
    );
    let doctor = feature_usage("doctor");
    assert!(
        doctor.contains(
            "`open`, `config`, `engine`, `terminal`, `features`, `ai`, `media`, `browser`, \
             `remote`, `variables`"
        ),
        "{doctor}"
    );
}

/// Every tabpage number reaches the move, past the nine a key reaches.
#[test]
fn a_tabpage_past_the_ninth_is_a_form_window_takes() {
    let mut m = Model::new();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "window".to_string(),
            verb: "to_tabpage_10".to_string(),
        },
    );
    let texts: Vec<String> = m
        .engine
        .messages
        .entries
        .iter()
        .map(|entry| entry.content().iter().map(|(_, t)| t.as_str()).collect())
        .collect();
    assert!(
        texts
            .iter()
            .all(|text| !text.contains(":View window takes")),
        "{texts:?}"
    );
}
