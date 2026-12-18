//! Live-nvim proof of `REGISTER_MAPPINGS_CHUNK`'s restore-then-set contract
//! across two runs: a second `register_mappings` call is what a
//! `Stage::CapsAnsweredLate`/`Stage::ProfileFlip` reissue sends
//! (`crates/view/src/native.rs`'s `reissue_mappings`), and only a live nvim
//! can say what `maparg` reads after it.
//!
//! `nvim_api/mappings.rs`'s own unit tests pin the chunk's Lua source and
//! the wire shape of its arguments; neither says what nvim's keymap table
//! actually holds once the chunk has run twice.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::borrow::Cow;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use view_core::msg::Msg;
use view_core::native::mappings::{MappingSpec, Rhs};
use view_core::native::submit_hold::LINE_REPORT_CHARS;
use view_engine::process::{Engine, EngineConfig};

const TICK: Duration = Duration::from_millis(500);

/// The next `Msg::MappingsClaimed` on `rx`, every other message discarded.
fn next_claims(rx: &mpsc::Receiver<Msg>) -> Vec<view_core::native::mappings::MappingClaim> {
    loop {
        match rx.recv_timeout(view_test_support::host_deadline(TICK)) {
            Ok(Msg::MappingsClaimed { claimed, .. }) => return claimed,
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                panic!("no Msg::MappingsClaimed arrived within the deadline")
            }
        }
    }
}

fn chord(lhs: &'static str) -> MappingSpec {
    MappingSpec {
        feature: "window",
        lhs: Cow::Borrowed(lhs),
        verb: "focus_left",
        rhs: Rhs::Keys("<C-w>h"),
    }
}

/// The pump and cutover are returned alongside the engine so the caller
/// keeps them alive for the test's whole body: dropped here, the pump would
/// stop routing replies before the test ever calls `register_mappings`.
fn spawn_attached() -> (
    Engine,
    u64,
    mpsc::Receiver<Msg>,
    view_engine::damage::DamagePump,
    view_engine::damage::SinkCutover,
) {
    spawn_attached_with(view_engine::UI_EXT_OPTIONS)
}

/// [`spawn_attached`] with a UI attached under `options`.
fn spawn_attached_with(
    options: &[&str],
) -> (
    Engine,
    u64,
    mpsc::Receiver<Msg>,
    view_engine::damage::DamagePump,
    view_engine::damage::SinkCutover,
) {
    let mut engine = Engine::spawn(EngineConfig::isolated()).unwrap();
    let channel = engine.api_info.channel_id;
    let (tx, rx) = mpsc::sync_channel(256);
    let (pump, cutover) = engine.start_pump(tx);
    engine.handle.ui_attach(80, 24, options).unwrap();
    engine.handle.register_bridge(channel).unwrap();
    (engine, channel, rx, pump, cutover)
}

/// `:View` ends at a `|` the way nvim's own commands do: the feature gets
/// the verb before the bar, and the command after it runs.
#[test]
fn a_view_command_hands_a_trailing_bar_command_to_nvim() {
    let (engine, channel, rx, _pump, _cutover) = spawn_attached();
    engine.handle.register_mappings(&[], channel).unwrap();
    let _ = next_claims(&rx);

    engine
        .handle
        .eval_str("execute('View ui panes tiles | vsplit')")
        .unwrap();
    let invoked = loop {
        match rx.recv_timeout(view_test_support::host_deadline(TICK)) {
            Ok(Msg::FeatureInvoke { feature, verb, .. }) => break (feature, verb),
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                panic!("no Msg::FeatureInvoke arrived within the deadline")
            }
        }
    };
    assert_eq!(invoked, ("ui".to_string(), "panes tiles".to_string()));
    assert_eq!(
        engine.handle.eval_str("winnr('$')").unwrap(),
        "2",
        "the vsplit after the bar never ran"
    );
}

/// The invocations and finished command lines on `rx`, in the order they
/// arrive, up to and including the first finished line.
fn until_line_ran(rx: &mpsc::Receiver<Msg>) -> Vec<String> {
    let mut seen = Vec::new();
    loop {
        match rx.recv_timeout(view_test_support::host_deadline(TICK)) {
            Ok(Msg::FeatureInvoke { feature, verb, .. }) => {
                seen.push(format!("invoke {feature} {verb}"));
            }
            Ok(Msg::CommandLineRan { line }) => {
                seen.push(format!("ran {line}"));
                return seen;
            }
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                panic!("no Msg::CommandLineRan arrived within the deadline: {seen:?}")
            }
        }
    }
}

/// nvim reports a submitted `:` line once it has run, after every
/// invocation the line made: a chained line, a line built by `:execute`, a
/// branch, a refused view command, an unknown command, an empty line, a
/// line a mapping types, a line that sleeps or waits before its view
/// command, and a line that leaves the editor in insert or terminal mode.
/// A line left with `<Esc>` and a mapping's `<Cmd>`
/// report nothing, so the next report is the next submitted line's.
#[test]
fn a_submitted_line_is_reported_after_the_invocations_it_made() {
    let (engine, channel, rx, _pump, _cutover) = spawn_attached();
    engine.handle.register_mappings(&[], channel).unwrap();
    let _ = next_claims(&rx);
    engine
        .handle
        .command("nnoremap Q <Cmd>View cmd map<CR> | nnoremap K :View typed map<CR>")
        .unwrap();
    // `:View` takes no bang, so nvim refuses the line before it runs
    let refused = ":View! tree open<CR>";
    let refused_ran = "ran View! tree open";
    for (keys, want) in [
        (
            ":View tree open<CR>",
            vec!["invoke tree open", "ran View tree open"],
        ),
        (
            ":View ai open | View picker files<CR>",
            vec![
                "invoke ai open",
                "invoke picker files",
                "ran View ai open | View picker files",
            ],
        ),
        (
            ":exe 'View ai open' | View picker files<CR>",
            vec![
                "invoke ai open",
                "invoke picker files",
                "ran exe 'View ai open' | View picker files",
            ],
        ),
        (
            ":if 1 | View a b | else | View c d | endif<CR>",
            vec![
                "invoke a b",
                "ran if 1 | View a b | else | View c d | endif",
            ],
        ),
        (refused, vec![refused_ran]),
        (":NoSuchCommand<CR>", vec!["ran NoSuchCommand"]),
        (":<CR>", vec!["ran "]),
        (
            ":View left out<Esc>:View after esc<CR>",
            vec!["invoke after esc", "ran View after esc"],
        ),
        (
            "Q:View after cmd<CR>",
            vec!["invoke cmd map", "invoke after cmd", "ran View after cmd"],
        ),
        ("K", vec!["invoke typed map", "ran View typed map"]),
        (
            ":lua vim.wait(10) vim.cmd('View after wait')<CR>",
            vec![
                "invoke after wait",
                "ran lua vim.wait(10) vim.cmd('View after wait')",
            ],
        ),
        (
            ":sleep 10m | View after sleep<CR>",
            vec!["invoke after sleep", "ran sleep 10m | View after sleep"],
        ),
        (
            ":startinsert | View after insert<CR>",
            vec!["invoke after insert", "ran startinsert | View after insert"],
        ),
        (
            "<Esc>:exe 'terminal cat' | startinsert<CR>",
            vec!["ran exe 'terminal cat' | startinsert"],
        ),
    ] {
        engine.handle.input(keys).unwrap();
        assert_eq!(until_line_ran(&rx), want, "{keys}");
    }
}

/// Sends `keys` with the damage before them drained, so every redraw they
/// cause reaches [`arriving_within`] behind a `RedrawReady` of its own.
fn typed(engine: &Engine, pump: &view_engine::damage::DamagePump, keys: &str) {
    let _ = pump.take_damage();
    engine.handle.input(keys).unwrap();
}

/// The invocations, finished command lines and shown prompts `rx` and
/// `pump` deliver within `quiet`, in the order they arrive. A prompt is
/// one [`shows_a_prompt`](view_core::native::submit_hold::shows_a_prompt)
/// reads as one, which is what ends the hold on the keys behind a line.
///
/// The caller drains `pump` with [`typed`] before sending the keys this
/// reads the answer to: the pump sends one `RedrawReady` per drain, so a
/// drain here, after the keys, would throw away a prompt nvim had already
/// drawn behind a token that is still queued.
fn arriving_within(
    rx: &mpsc::Receiver<Msg>,
    pump: &view_engine::damage::DamagePump,
    quiet: Duration,
) -> Vec<String> {
    let until = std::time::Instant::now() + quiet;
    let mut seen = Vec::new();
    while let Some(left) = until.checked_duration_since(std::time::Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(Msg::FeatureInvoke { feature, verb, .. }) => {
                seen.push(format!("invoke {feature} {verb}"));
            }
            Ok(Msg::CommandLineRan { line }) => seen.push(format!("ran {line}")),
            Ok(Msg::RedrawReady) => {
                let events = pump.take_damage();
                let prompts = events
                    .iter()
                    .filter(|event| view_core::native::submit_hold::shows_a_prompt(event));
                seen.extend(prompts.map(|event| format!("prompt {event:?}")));
            }
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => break,
        }
    }
    seen
}

/// A line that waits for a key partway through runs nothing past the wait
/// until the key is given. Where it waits at a prompt (`input()`, a
/// `confirm()` dialog, an `:s///c` question) nvim shows the prompt, which
/// releases the keys behind the line, and a line waiting at a `confirm()`
/// or `:s///c` question is reported there. A `getchar()` shows nothing and
/// reports nothing, and the keys behind it wait for the hold's bound.
#[test]
fn a_line_waiting_for_a_key_is_reported_once_it_has_run() {
    let (engine, channel, rx, pump, _cutover) = spawn_attached();
    engine.handle.register_mappings(&[], channel).unwrap();
    let _ = next_claims(&rx);
    engine
        .handle
        .command("call setline(1, ['a', 'b'])")
        .unwrap();
    let input = ":call input('q') | View after input<CR>";
    let confirm = ":call confirm('q?', \"&Yes\\n&No\") | View after confirm<CR>";
    let sub = ":%s/^/x/c | View after sub<CR>";
    let getchar = ":call getchar() | View after getchar<CR>";
    let ran = |line: &str| format!("ran {}", &line[1..line.len() - 4]);
    for (line, answer, prompted, waiting, after) in [
        (
            input,
            "y<CR>",
            true,
            vec![],
            vec!["invoke after input".to_string(), ran(input)],
        ),
        (
            confirm,
            "y",
            true,
            vec![ran(confirm)],
            vec!["invoke after confirm".to_string()],
        ),
        (
            sub,
            "yy",
            true,
            vec![ran(sub)],
            vec!["invoke after sub".to_string()],
        ),
        (
            getchar,
            "z",
            false,
            vec![],
            vec!["invoke after getchar".to_string(), ran(getchar)],
        ),
    ] {
        let plain = |seen: Vec<String>| {
            let shown = seen.iter().any(|seen| seen.starts_with("prompt "));
            let rest: Vec<String> = seen
                .into_iter()
                .filter(|seen| !seen.starts_with("prompt "))
                .collect();
            (shown, rest)
        };
        typed(&engine, &pump, line);
        assert_eq!(
            plain(arriving_within(
                &rx,
                &pump,
                view_test_support::host_deadline(Duration::from_millis(300))
            )),
            (prompted, waiting),
            "while waiting for a key: {line}"
        );
        typed(&engine, &pump, answer);
        let settled = view_test_support::host_deadline(TICK);
        assert_eq!(
            plain(arriving_within(&rx, &pump, settled)).1,
            after,
            "{line}"
        );
    }
}

/// A bare `:autocmd!` the line itself runs clears the default group and
/// leaves the line's own report hooks, which live in a group of their
/// own.
#[test]
fn a_bare_autocmd_clear_leaves_the_lines_report() {
    let (engine, channel, rx, _pump, _cutover) = spawn_attached();
    engine.handle.register_mappings(&[], channel).unwrap();
    let _ = next_claims(&rx);
    engine
        .handle
        .input(":exe 'autocmd!' | View after clear<CR>")
        .unwrap();
    assert_eq!(
        until_line_ran(&rx),
        vec![
            "invoke after clear",
            "ran exe 'autocmd!' | View after clear"
        ]
    );
}

/// Under a UI that draws nvim's own messages, a line that ends at a
/// hit-enter prompt is reported at the prompt, and a line waiting in
/// `getchar()` is reported only once it has run.
#[test]
fn a_hit_enter_prompt_reports_its_line_under_a_ui_drawing_messages() {
    let (engine, channel, rx, pump, _cutover) = spawn_attached_with(&[]);
    engine.handle.register_mappings(&[], channel).unwrap();
    let _ = next_claims(&rx);
    let echo = ":echo \"a\\nb\" | View after echo<CR>";
    engine.handle.input(echo).unwrap();
    assert_eq!(
        until_line_ran(&rx),
        vec!["invoke after echo", "ran echo \"a\\nb\" | View after echo"]
    );
    let mode = engine.handle.request("nvim_get_mode", vec![]).unwrap();
    assert!(
        format!("{mode}").contains("\"mode\": \"r\""),
        "{echo}: {mode}"
    );
    engine.handle.input("<CR>").unwrap();

    typed(&engine, &pump, ":call getchar() | View after getchar<CR>");
    assert_eq!(
        arriving_within(
            &rx,
            &pump,
            view_test_support::host_deadline(Duration::from_millis(300))
        ),
        Vec::<String>::new(),
        "reported while waiting in getchar()"
    );
    engine.handle.input("z").unwrap();
    assert_eq!(
        until_line_ran(&rx),
        vec![
            "invoke after getchar",
            "ran call getchar() | View after getchar"
        ]
    );
}

/// Clearing view's autocmd group removes the report, and registering the
/// command again puts it back and answers that it had been gone, carrying
/// the count it was sent: the line after the registration is reported. The
/// clearing line's own report, made before it ran, still arrives, and it
/// names that line. A registration that finds the report in place answers
/// as well, since no line is left waiting to report.
#[test]
fn registering_the_command_again_restores_the_report() {
    let (engine, channel, rx, pump, _cutover) = spawn_attached();
    engine.handle.register_mappings(&[], channel).unwrap();
    let _ = next_claims(&rx);
    typed(&engine, &pump, ":autocmd! view_line_ran<CR>:View one x<CR>");
    assert_eq!(
        arriving_within(
            &rx,
            &pump,
            view_test_support::host_deadline(Duration::from_millis(300))
        ),
        vec!["invoke one x", "ran autocmd! view_line_ran"],
        "a line was reported with the group cleared"
    );
    for armed in [7, 8] {
        assert_eq!(
            restored(&engine, &rx, armed),
            Some(armed),
            "registration with {armed} armed"
        );
    }
    // `nvim_input` reaches typeahead ahead of a queued notification
    engine.handle.input(":View two x<CR>").unwrap();
    assert_eq!(until_line_ran(&rx), vec!["invoke two x", "ran View two x"]);
}

/// Sends the registration with `armed` lines armed, and the count nvim
/// answers it with, if any.
fn restored(engine: &Engine, rx: &mpsc::Receiver<Msg>, armed: u64) -> Option<u64> {
    engine.handle.restore_line_report(armed).unwrap();
    // a request is answered only after the notification sent before it
    engine.handle.eval_str("1").unwrap();
    std::iter::from_fn(|| rx.try_recv().ok()).find_map(|msg| match msg {
        Msg::LineReportRestored { armed } => Some(armed),
        _ => None,
    })
}

/// A registration sent while a line waits in `input()` or `getchar()`,
/// with the report in place, answers nothing: that line reports once it
/// has run, and the line view kept for it is still owed. Once the line has
/// reported, the registration answers.
#[test]
fn a_line_waiting_for_a_key_keeps_the_registration_from_answering() {
    let (engine, channel, rx, _pump, _cutover) = spawn_attached();
    engine.handle.register_mappings(&[], channel).unwrap();
    let _ = next_claims(&rx);
    for (line, answer) in [
        (":call input('q') | View after input<CR>", "y<CR>"),
        (":call getchar() | View after getchar<CR>", "z"),
    ] {
        engine.handle.input(line).unwrap();
        assert_eq!(restored(&engine, &rx, 3), None, "while waiting: {line}");
        engine.handle.input(answer).unwrap();
        let ran = format!("ran {}", &line[1..line.len() - 4]);
        assert_eq!(until_line_ran(&rx).last(), Some(&ran), "{line}");
        assert_eq!(restored(&engine, &rx, 4), Some(4), "once run: {line}");
    }
}

/// A registration that runs while a mapping's `<Cmd>` waits in `vim.wait`,
/// with a `:` line typed behind it still unread, answers nothing: the line
/// has no hooks yet and reports once nvim reads it.
#[test]
fn a_line_still_in_typeahead_keeps_the_registration_from_answering() {
    let (engine, channel, rx, _pump, _cutover) = spawn_attached();
    engine.handle.register_mappings(&[], channel).unwrap();
    let _ = next_claims(&rx);
    engine
        .handle
        .command("nnoremap <F2> <Cmd>lua vim.wait(400)<CR>")
        .unwrap();
    engine.handle.input("<F2>:View late x<CR>").unwrap();
    engine.handle.eval_str("1").unwrap();
    assert_eq!(restored(&engine, &rx, 3), None, "behind the wait");
    assert_eq!(
        until_line_ran(&rx).last().map(String::as_str),
        Some("ran View late x")
    );
    assert_eq!(restored(&engine, &rx, 4), Some(4), "once run");
}

/// A line waiting at a `confirm()` or `:s///c` question has been reported
/// there, so it owes nothing, and a registration sent during the question
/// answers.
#[test]
fn a_line_reported_at_its_question_lets_the_registration_answer() {
    let (engine, channel, rx, _pump, _cutover) = spawn_attached();
    engine.handle.register_mappings(&[], channel).unwrap();
    let _ = next_claims(&rx);
    engine
        .handle
        .command("call setline(1, ['a', 'b'])")
        .unwrap();
    for (line, answer) in [
        (
            ":call confirm('q?', \"&Yes\\n&No\") | View after confirm<CR>",
            "y",
        ),
        (":%s/^/x/c | View after sub<CR>", "yy"),
    ] {
        engine.handle.input(line).unwrap();
        let ran = format!("ran {}", &line[1..line.len() - 4]);
        assert_eq!(until_line_ran(&rx).last(), Some(&ran), "{line}");
        assert_eq!(
            restored(&engine, &rx, 5),
            Some(5),
            "at the question: {line}"
        );
        engine.handle.input(answer).unwrap();
        engine.handle.eval_str("1").unwrap();
    }
}

/// The report carries the line's first [`LINE_REPORT_CHARS`] characters.
#[test]
fn a_long_line_is_reported_cut_to_the_cap() {
    let (engine, channel, rx, _pump, _cutover) = spawn_attached();
    engine.handle.register_mappings(&[], channel).unwrap();
    let _ = next_claims(&rx);
    let text = format!("echo '{}'", "é".repeat(LINE_REPORT_CHARS * 4));
    engine.handle.input(&format!(":{text}<CR>")).unwrap();
    let want: String = text.chars().take(LINE_REPORT_CHARS).collect();
    assert_eq!(until_line_ran(&rx), vec![format!("ran {want}")]);
}

/// The next `Msg::FeatureInvoke` on `rx`, as its feature and verb.
fn next_invoke(rx: &mpsc::Receiver<Msg>) -> (String, String) {
    loop {
        match rx.recv_timeout(view_test_support::host_deadline(TICK)) {
            Ok(Msg::FeatureInvoke { feature, verb, .. }) => return (feature, verb),
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                panic!("no Msg::FeatureInvoke arrived within the deadline")
            }
        }
    }
}

/// The path `:View dvr export` and `:View dvr play` are given reaches view
/// as typed, since it names a file on view's machine and the engine may
/// run on another: no `~`, variable or directory of the engine's is read
/// into it, and a run of blanks stays in the name.
#[test]
fn an_export_path_reaches_view_as_typed() {
    let (engine, channel, rx, _pump, _cutover) = spawn_attached();
    engine.handle.register_mappings(&[], channel).unwrap();
    let _ = next_claims(&rx);
    let dir = view_test_support::ScratchDir::new("export-path").unwrap();
    engine
        .handle
        .eval_str(&format!("execute('cd {}')", dir.path().display()))
        .unwrap();
    let paths = [
        ("View dvr export ~/x.vdvr", "export ~/x.vdvr"),
        ("View dvr  export   a  b.vdvr", "export   a  b.vdvr"),
        ("View dvr play c.vdvr", "play c.vdvr"),
        ("View dvr export $HOME/e.vdvr", "export $HOME/e.vdvr"),
        (r"View dvr play a\ b.vdvr", r"play a\ b.vdvr"),
    ];
    for (typed, want) in paths {
        engine
            .handle
            .eval_str(&format!("execute('{typed}')"))
            .unwrap();
        assert_eq!(
            next_invoke(&rx),
            ("dvr".to_owned(), want.to_owned()),
            "{typed}"
        );
    }
    for (typed, want) in [
        ("View dvr export", "export"),
        ("View ui  panes tiles", "panes tiles"),
    ] {
        engine
            .handle
            .eval_str(&format!("execute('{typed}')"))
            .unwrap();
        let feature = typed.split_whitespace().nth(1).unwrap().to_owned();
        assert_eq!(next_invoke(&rx), (feature, want.to_owned()), "{typed}");
    }
}

/// A key that invokes view answers with the keys nvim matches for it, the
/// leader resolved, and a chord sending nvim keys of its own answers with
/// none.
#[test]
fn an_invoking_claim_carries_the_keys_nvim_matches() {
    let (engine, channel, rx, _pump, _cutover) = spawn_attached();
    engine
        .handle
        .eval_str("execute('let mapleader = \" \"')")
        .unwrap();
    let specs = [
        MappingSpec {
            feature: "ai",
            lhs: Cow::Borrowed("<leader>ai"),
            verb: "toggle",
            rhs: Rhs::Invoke,
        },
        MappingSpec {
            feature: "window",
            lhs: Cow::Borrowed("<S-M-Left>"),
            verb: "close",
            rhs: Rhs::Invoke,
        },
        chord("<D-Left>"),
    ];
    engine.handle.register_mappings(&specs, channel).unwrap();
    let claimed = next_claims(&rx);
    let keys = |lhs: &str| {
        claimed
            .iter()
            .find(|c| c.lhs == lhs)
            .unwrap_or_else(|| panic!("no claim for {lhs}: {claimed:?}"))
            .keys
            .clone()
    };
    assert_eq!(keys("<leader>ai").as_deref(), Some("<Space>ai"));
    assert_eq!(keys("<S-M-Left>").as_deref(), Some("<M-S-Left>"));
    assert_eq!(keys("<D-Left>"), None);
}

/// The registration reads the user's own normal-mode keys, the leader
/// resolved, and `'timeoutlen'`, ahead of the claims in the same reply.
#[test]
fn a_registration_reads_the_users_own_keys_and_timeoutlen() {
    let (engine, channel, rx, _pump, _cutover) = spawn_attached();
    for setup in [
        "execute('let mapleader = \" \"')",
        "execute('nnoremap <leader>fg :echo<CR>')",
        "execute('set timeoutlen=300')",
    ] {
        engine.handle.eval_str(setup).unwrap();
    }
    engine.handle.register_mappings(&[], channel).unwrap();
    let (keys, timeoutlen) = loop {
        match rx.recv_timeout(view_test_support::host_deadline(TICK)) {
            Ok(Msg::UserMappingsRead {
                keys, timeoutlen, ..
            }) => break (keys, timeoutlen),
            Ok(Msg::MappingsClaimed { .. }) => panic!("the claims came before the user's keys"),
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                panic!("no Msg::UserMappingsRead arrived within the deadline")
            }
        }
    };
    assert!(keys.iter().any(|k| k == "<Space>fg"), "{keys:?}");
    assert_eq!(timeoutlen, Some(Duration::from_millis(300)));
}

/// A mapping of the user's that one of view's keys replaced is no key of
/// theirs any more, since nvim runs view's.
#[test]
fn a_registration_leaves_out_the_users_keys_it_claimed() {
    let (engine, channel, rx, _pump, _cutover) = spawn_attached();
    for setup in [
        "execute('let mapleader = \" \"')",
        "execute('nnoremap <leader>ff :echo<CR>')",
        "execute('nnoremap <leader>fg :echo<CR>')",
    ] {
        engine.handle.eval_str(setup).unwrap();
    }
    let specs = [MappingSpec {
        feature: "picker",
        lhs: Cow::Borrowed("<leader>ff"),
        verb: "files",
        rhs: Rhs::Invoke,
    }];
    engine.handle.register_mappings(&specs, channel).unwrap();
    let (keys, _) = next_user_keys(&rx);
    assert!(keys.iter().any(|k| k == "<Space>fg"), "{keys:?}");
    assert!(!keys.iter().any(|k| k == "<Space>ff"), "{keys:?}");
}

/// With no record of views, as in a default session, or with a record
/// holding no other live view, a key sends the one notification to the
/// channel that registered it, as it always has; beside another live view
/// it sends through `view_send`, to every view in the record.
#[test]
fn a_key_notifies_its_channel_alone_and_every_view_beside_another() {
    let (engine, channel, rx, _pump, _cutover) = spawn_attached();
    let specs = [MappingSpec {
        feature: "picker",
        lhs: Cow::Borrowed("<M-p>"),
        verb: "files",
        rhs: Rhs::Invoke,
    }];
    let rhs = || engine.handle.eval_str("maparg('<M-p>', 'n')").unwrap();
    let baked = format!("<Cmd>call rpcnotify({channel}, 'view_invoke', 'picker', 'files')<CR>");
    let other = engine.handle.eval_str("jobstart(['cat'])").unwrap();
    for (record, shared) in [
        (None, false),
        (Some(format!("[{channel}]")), false),
        (Some(format!("[{channel}, 999999]")), false),
        (Some(format!("[{channel}, {other}]")), true),
    ] {
        if let Some(record) = &record {
            engine
                .handle
                .command(&format!("let g:view_channels = {record}"))
                .unwrap();
        }
        engine.handle.register_mappings(&specs, channel).unwrap();
        let _ = next_claims(&rx);
        let want = if shared {
            "<Cmd>lua view_send('view_invoke', 'picker', 'files')<CR>".to_owned()
        } else {
            baked.clone()
        };
        assert_eq!(rhs(), want, "record {record:?}");
    }
    engine.handle.input("<M-p>").unwrap();
    assert_eq!(
        next_invoke(&rx),
        ("picker".to_string(), "files".to_string())
    );
}

/// Where `g:view_channels` is set, `:View` and the line report reach every
/// view in it, whichever view registered the command last.
#[test]
fn a_view_line_reaches_every_view_in_the_record() {
    let (engine, channel, rx, _pump, _cutover) = spawn_attached();
    let other: u64 = engine
        .handle
        .eval_str("jobstart(['cat'])")
        .unwrap()
        .parse()
        .unwrap();
    engine.handle.register_mappings(&[], other).unwrap();
    let _ = next_claims(&rx);
    engine
        .handle
        .command(&format!("let g:view_channels = [{other}, {channel}]"))
        .unwrap();
    engine.handle.input(":View picker files<CR>").unwrap();
    assert_eq!(
        until_line_ran(&rx),
        ["invoke picker files", "ran View picker files"]
    );
}

/// A channel id nvim has not opened, standing for a view whose channel
/// closed and was freed.
const CLOSED: u64 = 999_999;

/// A view that dies while nvim runs an autocommand that reaches the event
/// loop leaves nvim's UIs with no `UILeave`, so `g:view_channels` keeps its
/// closed channel and the view left is never told it is alone. A `:View`
/// line then drops that channel from the record and tells the views left
/// how many remain ahead of the invocation, which the view left alone owns
/// with no key of its own before it. With no open view in the record the
/// line raises an error.
#[test]
fn a_view_line_beside_a_closed_channel_reaches_the_view_left_alone() {
    let (engine, channel, rx, _pump, _cutover) = spawn_attached();
    engine.handle.register_mappings(&[], channel).unwrap();
    let _ = next_claims(&rx);
    // one request, so no `SafeState` between the two repairs the record
    // before the line reads it
    engine
        .handle
        .command(&format!(
            "let g:view_channels = [{channel}, {CLOSED}] | View picker files"
        ))
        .unwrap();
    let mut told = None;
    loop {
        match rx.recv_timeout(view_test_support::host_deadline(TICK)) {
            Ok(Msg::ViewsAttached { count }) => told = Some(count),
            Ok(Msg::FeatureInvoke { feature, verb, .. }) => {
                assert_eq!((feature.as_str(), verb.as_str()), ("picker", "files"));
                break;
            }
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                panic!("no Msg::FeatureInvoke arrived within the deadline")
            }
        }
    }
    assert_eq!(told, Some(1), "the view left was not told it is alone");
    assert_eq!(
        engine.handle.eval_str("string(g:view_channels)").unwrap(),
        format!("[{channel}]")
    );

    let refused = engine.handle.command(&format!(
        "let g:view_channels = [{CLOSED}] | View picker files"
    ));
    assert!(
        refused
            .as_ref()
            .is_err_and(|err| err.to_string().contains("No view is attached")),
        "{refused:?}"
    );
}

/// While another live view is in `g:view_channels`, a registration only
/// adds or replaces view's keys and never reads one as the user's, and the
/// registration of a view left alone puts back what the keys shadowed.
#[test]
fn a_registration_beside_another_view_keeps_the_keys_and_what_they_shadowed() {
    let (engine, channel, rx, _pump, _cutover) = spawn_attached();
    engine
        .handle
        .command("nnoremap <M-x> :let g:mine = 1<CR>")
        .unwrap();
    let both = [chord("<M-x>"), chord("<M-y>")];
    engine.handle.register_mappings(&both, channel).unwrap();
    let _ = next_claims(&rx);
    let other = engine.handle.eval_str("jobstart(['cat'])").unwrap();
    engine
        .handle
        .command(&format!("let g:view_channels = [{channel}, {other}]"))
        .unwrap();
    let rhs = |lhs: &str| {
        engine
            .handle
            .eval_str(&format!("maparg('{lhs}', 'n')"))
            .unwrap()
    };

    engine.handle.register_mappings(&[], channel).unwrap();
    let _ = next_claims(&rx);
    assert_eq!(
        rhs("<M-x>"),
        "<C-W>h",
        "a pass beside another view removed a key"
    );
    assert_eq!(
        rhs("<M-y>"),
        "<C-W>h",
        "a pass beside another view removed a key"
    );

    engine.handle.register_mappings(&both, channel).unwrap();
    let had = |claimed: &[view_core::native::mappings::MappingClaim], lhs: &str| {
        claimed
            .iter()
            .find(|c| c.lhs == lhs)
            .map(|c| c.had_user_mapping)
    };
    let claimed = next_claims(&rx);
    assert_eq!(had(&claimed, "<M-x>"), Some(true), "{claimed:?}");
    assert_eq!(had(&claimed, "<M-y>"), Some(false), "{claimed:?}");

    engine
        .handle
        .command(&format!("let g:view_channels = [{channel}]"))
        .unwrap();
    engine.handle.register_mappings(&[], channel).unwrap();
    let _ = next_claims(&rx);
    assert_eq!(rhs("<M-x>"), ":let g:mine = 1<CR>");
    assert_eq!(rhs("<M-y>"), "");
}

/// The next `Msg::UserMappingsRead` on `rx`, every other message discarded.
fn next_user_keys(rx: &mpsc::Receiver<Msg>) -> (Vec<String>, Option<Duration>) {
    loop {
        match rx.recv_timeout(view_test_support::host_deadline(TICK)) {
            Ok(Msg::UserMappingsRead {
                keys, timeoutlen, ..
            }) => return (keys, timeoutlen),
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                panic!("no Msg::UserMappingsRead arrived within the deadline")
            }
        }
    }
}

/// The command-line mappings of the next `Msg::UserMappingsRead` on `rx`,
/// as `(lhs, rhs, abbr, expr)`.
fn next_cmdline_maps(rx: &mpsc::Receiver<Msg>) -> Vec<(String, String, bool, bool)> {
    loop {
        match rx.recv_timeout(view_test_support::host_deadline(TICK)) {
            Ok(Msg::UserMappingsRead { cmdline, .. }) => {
                return cmdline
                    .into_iter()
                    .map(|map| (map.lhs, map.rhs, map.abbr, map.expr))
                    .collect()
            }
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                panic!("no Msg::UserMappingsRead arrived within the deadline")
            }
        }
    }
}

fn row(lhs: &str, rhs: &str, abbr: bool, expr: bool) -> (String, String, bool, bool) {
    (lhs.to_string(), rhs.to_string(), abbr, expr)
}

/// The registration reads the user's command-line abbreviations and
/// mappings from the real engine, an `<expr>` one flagged, and a
/// `cabbrev` a config sets on `User VeryLazy` is read again on the bridge.
#[test]
fn a_registration_reads_the_users_command_line_abbreviations_and_mappings() {
    let (engine, channel, rx, _pump, _cutover) = spawn_attached();
    for setup in [
        "execute('cabbrev vo View ai open')",
        "execute('cnoremap vv View ai open')",
        "execute('cmap <expr> ww \"View\"')",
        "execute('autocmd User VeryLazy cabbrev vl View tree toggle')",
    ] {
        engine.handle.eval_str(setup).unwrap();
    }
    engine.handle.register_mappings(&[], channel).unwrap();
    let maps = next_cmdline_maps(&rx);
    for expected in [
        row("vo", "View ai open", true, false),
        row("vv", "View ai open", false, false),
        row("ww", "\"View\"", false, true),
    ] {
        assert!(maps.contains(&expected), "{expected:?} in {maps:?}");
    }
    assert!(!maps.iter().any(|map| map.0 == "vl"), "{maps:?}");

    engine
        .handle
        .eval_str("execute('doautocmd User VeryLazy')")
        .unwrap();
    let maps = next_cmdline_maps(&rx);
    assert!(
        maps.contains(&row("vl", "View tree toggle", true, false)),
        "{maps:?}"
    );

    // a sourced file and a command typed at the prompt fire none of the
    // buffer or lazy-load events
    let dir = view_test_support::ScratchDir::new("cmdline-maps-reread").unwrap();
    let sourced = dir.join("abbrevs.vim");
    std::fs::write(&sourced, "cabbrev vs View tree toggle\n").unwrap();
    engine
        .handle
        .eval_str(&format!("execute('source {}')", sourced.display()))
        .unwrap();
    let maps = next_cmdline_maps(&rx);
    assert!(
        maps.contains(&row("vs", "View tree toggle", true, false)),
        "{maps:?}"
    );
    engine.handle.input(":cabbrev vx View ai open<CR>").unwrap();
    let maps = next_cmdline_maps(&rx);
    assert!(
        maps.contains(&row("vx", "View ai open", true, false)),
        "{maps:?}"
    );
    engine.handle.input(":cunabbrev vx<CR>").unwrap();
    let maps = next_cmdline_maps(&rx);
    assert!(!maps.iter().any(|map| map.0 == "vx"), "{maps:?}");
}

/// A mapping a config sets on `User VeryLazy`, after the registration read
/// the user's keys, is read again and sent on the bridge, and view's own
/// keys stay out of it.
#[test]
fn a_mapping_set_on_very_lazy_is_read_again() {
    let (engine, channel, rx, _pump, _cutover) = spawn_attached();
    for setup in [
        "execute('let mapleader = \" \"')",
        "execute('autocmd User VeryLazy nnoremap <leader>fz :echo<CR>')",
        "execute('set timeoutlen=400')",
    ] {
        engine.handle.eval_str(setup).unwrap();
    }
    let specs = [MappingSpec {
        feature: "ai",
        lhs: Cow::Borrowed("<leader>ai"),
        verb: "toggle",
        rhs: Rhs::Invoke,
    }];
    engine.handle.register_mappings(&specs, channel).unwrap();
    let (first, _) = next_user_keys(&rx);
    assert!(!first.iter().any(|k| k == "<Space>fz"), "{first:?}");

    engine
        .handle
        .eval_str("execute('doautocmd User VeryLazy')")
        .unwrap();
    let (keys, timeoutlen) = next_user_keys(&rx);
    assert!(keys.iter().any(|k| k == "<Space>fz"), "{keys:?}");
    assert!(!keys.iter().any(|k| k == "<Space>ai"), "{keys:?}");
    assert_eq!(timeoutlen, Some(Duration::from_millis(400)));
}

/// Opening a file raises `FileType`, `BufEnter` and `BufWinEnter`, and the
/// user's keys are walked once for the three. Each walk reads every global
/// normal-mode map, so one per event is paid on every buffer switch.
#[test]
fn opening_a_file_walks_the_users_keys_once() {
    let (engine, channel, rx, _pump, _cutover) = spawn_attached();
    engine.handle.register_mappings(&[], channel).unwrap();
    let _ = next_user_keys(&rx);
    // counts the walks from outside the chunk, since nvim_get_keymap('n')
    // is read nowhere else in it once the registration has returned
    engine
        .handle
        .eval_str(
            "execute('lua local get = vim.api.nvim_get_keymap; \
             vim.g.walks = 0; \
             vim.api.nvim_get_keymap = function(m) \
             if m == \"n\" then vim.g.walks = vim.g.walks + 1 end \
             return get(m) end')",
        )
        .unwrap();
    let dir = view_test_support::ScratchDir::new("keys-walk").unwrap();
    let file = dir.join("walked.lua");
    engine
        .handle
        .eval_str(&format!("execute('edit {}')", file.display()))
        .unwrap();
    engine
        .handle
        .eval_str("execute('lua vim.wait(200, function() return false end)')")
        .unwrap();
    assert_eq!(engine.handle.eval_str("&filetype").unwrap(), "lua");
    assert_eq!(engine.handle.eval_str("g:walks").unwrap(), "1");
}

/// A change to `'timeoutlen'` or `'timeout'` is read again and sent, with
/// `None` while nvim waits for good.
#[test]
fn a_change_to_the_mapping_timeout_is_read_again() {
    let (engine, channel, rx, _pump, _cutover) = spawn_attached();
    engine.handle.register_mappings(&[], channel).unwrap();
    let _ = next_user_keys(&rx);
    engine
        .handle
        .eval_str("execute('set timeoutlen=700')")
        .unwrap();
    let (_, timeoutlen) = next_user_keys(&rx);
    assert_eq!(timeoutlen, Some(Duration::from_millis(700)));
    engine.handle.eval_str("execute('set notimeout')").unwrap();
    let (_, timeoutlen) = next_user_keys(&rx);
    assert_eq!(timeoutlen, None);
}

/// An idle moment compares the maps nvim holds with the ones last read,
/// walks nothing more where they are the same, and reads a buffer mapping
/// a deferred callback set.
#[test]
fn an_idle_moment_reads_a_mapping_set_late() {
    let (engine, channel, rx, _pump, _cutover) = spawn_attached();
    engine
        .handle
        .eval_str("execute('let mapleader = \" \"')")
        .unwrap();
    engine.handle.register_mappings(&[], channel).unwrap();
    let _ = next_user_keys(&rx);
    engine
        .handle
        .eval_str(
            "execute('lua local get = vim.api.nvim_get_keymap; \
             vim.g.walks = 0; \
             vim.api.nvim_get_keymap = function(m) \
             if m == \"n\" then vim.g.walks = vim.g.walks + 1 end \
             return get(m) end')",
        )
        .unwrap();
    let idle = || {
        for step in [
            "execute('doautocmd CursorHold')",
            "execute('lua vim.wait(100, function() return false end)')",
        ] {
            engine.handle.eval_str(step).unwrap();
        }
    };
    idle();
    assert_eq!(engine.handle.eval_str("g:walks").unwrap(), "1");

    engine
        .handle
        .eval_str(
            "execute('lua vim.defer_fn(function() \
             vim.keymap.set(\"n\", \"<leader>hs\", \":echo<CR>\", \
             { buffer = 0 }) end, 10)')",
        )
        .unwrap();
    engine
        .handle
        .eval_str("execute('lua vim.wait(100, function() return false end)')")
        .unwrap();
    idle();
    let (keys, _) = next_user_keys(&rx);
    assert!(keys.iter().any(|k| k == "<Space>hs"), "{keys:?}");
}

/// A plugin lazy.nvim loads on a tick after a file open's walk has run
/// raises its own `User LazyLoad`, and the map it set is read by a walk of
/// its own.
#[test]
fn a_lazy_load_after_a_file_open_walks_the_users_keys_again() {
    let (engine, channel, rx, _pump, _cutover) = spawn_attached();
    engine
        .handle
        .eval_str("execute('let mapleader = \" \"')")
        .unwrap();
    engine.handle.register_mappings(&[], channel).unwrap();
    let _ = next_user_keys(&rx);
    let dir = view_test_support::ScratchDir::new("keys-rewalk").unwrap();
    let file = dir.join("opened.lua");
    engine
        .handle
        .eval_str(&format!("execute('edit {}')", file.display()))
        .unwrap();
    // lets the open's scheduled walk run before the map exists, so only a
    // later walk can read it
    engine
        .handle
        .eval_str("execute('lua vim.wait(200, function() return false end)')")
        .unwrap();
    for later in [
        "execute('nnoremap <leader>lz :echo<CR>')",
        "execute('doautocmd User LazyLoad')",
    ] {
        engine.handle.eval_str(later).unwrap();
    }
    let (keys, _) = next_user_keys(&rx);
    assert!(keys.iter().any(|k| k == "<Space>lz"), "{keys:?}");
}

/// nvim's own default mappings are among the user's keys, and a surface
/// with a window of its own passes them on the way a tile does. Its buffer
/// is not modifiable, so a default that edits (`&` repeating the last `:s`,
/// the `gcc` comment toggle) changes nothing there, and the buffer the
/// last `:s` ran in is left alone too.
#[test]
fn a_default_mapping_typed_in_a_surface_window_changes_no_buffer() {
    let (engine, _channel, _rx, _pump, _cutover) = spawn_attached();
    for setup in [
        "execute('call setline(1, \"axa\")')",
        "execute('s/x/y/')",
        "execute('call setline(1, \"axa\")')",
    ] {
        engine.handle.eval_str(setup).unwrap();
    }
    let win = engine
        .handle
        .open_native_window_sync(
            view_core::native::geometry::NativeSurface::Tree,
            view_core::msg::WinSplit::Left,
            30,
            true,
        )
        .unwrap()
        .expect("the surface window opened");
    // text in the surface buffer for the defaults to match, put there
    // around its own modifiable setting, which is what is under test
    engine
        .handle
        .eval_str(
            "execute('lua local m = vim.bo.modifiable; \
             vim.bo.modifiable = true; \
             vim.api.nvim_buf_set_lines(0, 0, -1, false, {\"axa\"}); \
             vim.bo.modifiable = m; vim.bo.commentstring = \"#%s\"')",
        )
        .unwrap();
    let surface_lines = || {
        engine
            .handle
            .eval_str("join(getline(1, '$'), '|')")
            .unwrap()
    };
    assert_eq!(surface_lines(), "axa");
    for keys in ["&", "gcc"] {
        engine.handle.feed_keys(keys).unwrap();
        engine.handle.eval_str("1").unwrap();
    }
    assert_eq!(
        engine.handle.eval_str("win_getid()").unwrap(),
        win.0.to_string(),
        "the keys ran outside the surface window"
    );
    assert_eq!(surface_lines(), "axa");
    assert_eq!(engine.handle.eval_str("&modifiable").unwrap(), "0");
    assert_eq!(
        engine
            .handle
            .eval_str("join(getbufline(1, 1, '$'), '|')")
            .unwrap(),
        "axa"
    );
}

/// A second registration that reissues the same chord must not report it as
/// taken from a user: the previous run's own claim is not a user mapping,
/// so the reissue's own claim for the same key must answer
/// `had_user_mapping: false`.
#[test]
fn a_reissue_claims_no_key_from_itself() {
    let (engine, channel, rx, _pump, _cutover) = spawn_attached();
    let specs = [chord("<D-Left>")];

    engine.handle.register_mappings(&specs, channel).unwrap();
    let first = next_claims(&rx);
    let first_claim = first
        .iter()
        .find(|c| c.lhs == "<D-Left>")
        .expect("the first run must claim <D-Left>");
    assert!(
        !first_claim.had_user_mapping,
        "nothing was mapped there before the first run: {first:?}"
    );

    engine.handle.register_mappings(&specs, channel).unwrap();
    let second = next_claims(&rx);
    let second_claim = second
        .iter()
        .find(|c| c.lhs == "<D-Left>")
        .expect("the reissue must claim <D-Left>");
    assert!(
        !second_claim.had_user_mapping,
        "a reissue over its own prior registration is not a user mapping taken: {second:?}"
    );
}

/// A registration that lands on a user's own mapping, then a reissue that
/// drops the chord (a flip to the editor profile), must give the user's
/// mapping back -- `maparg` after the second run reads what the user
/// wrote.
#[test]
fn a_flip_gives_back_the_user_mapping_it_took() {
    let (engine, channel, rx, _pump, _cutover) = spawn_attached();
    let user_rhs = ":echo 'mine'<CR>";
    engine
        .handle
        .request(
            "nvim_set_keymap",
            vec![
                rmpv::Value::from("n"),
                rmpv::Value::from("<D-Left>"),
                rmpv::Value::from(user_rhs),
                rmpv::Value::Map(vec![(
                    rmpv::Value::from("noremap"),
                    rmpv::Value::from(true),
                )]),
            ],
        )
        .expect("planting the user's own mapping");

    let specs = [chord("<D-Left>")];
    engine.handle.register_mappings(&specs, channel).unwrap();
    let claimed = next_claims(&rx);
    let claim = claimed
        .iter()
        .find(|c| c.lhs == "<D-Left>")
        .expect("the first run must claim <D-Left>");
    assert!(
        claim.had_user_mapping,
        "the user's own mapping was there before the first run: {claimed:?}"
    );

    // the flip to the editor profile: no chords in the reissue's specs
    engine.handle.register_mappings(&[], channel).unwrap();
    let _ = next_claims(&rx);

    let read_back = engine
        .handle
        .request(
            "nvim_exec_lua",
            vec![
                rmpv::Value::from("return vim.fn.maparg(..., 'n')"),
                rmpv::Value::Array(vec![rmpv::Value::from("<D-Left>")]),
            ],
        )
        .expect("reading maparg back after the flip");
    assert_eq!(
        read_back.as_str(),
        Some(user_rhs),
        "the flip must give the user's own mapping back, read: {read_back:?}"
    );
}

/// Every chord's `with_super` spelling beside its `with_alt` spelling, both
/// registered in the one session: `no_two_chords_share_a_spelling_under_
/// either_modifier` (`chords.rs`) pins this over the table alone, and this
/// is nvim's own answer once the 92 rows are real keymaps. Each of the 92
/// must claim (nothing was mapped there before), `maparg` must answer
/// non-empty for each, and `keytrans` must read 92 distinct forms -- proof
/// that no two of the table's spellings collapse to the same key once nvim
/// normalizes them.
#[test]
fn every_chord_spelling_registers_as_its_own_key() {
    let (engine, channel, rx, _pump, _cutover) = spawn_attached();

    // built with `DesktopChord::lhs`, the same call `view-native`'s
    // `chord_plan` makes to respell a derived row under a settled modifier
    // -- view-engine cannot depend on view-native (dependency direction),
    // so this reads the production spelling function directly, past the
    // compiled-in `with_super`/`with_alt` fields.
    use view_core::native::chords::DesktopModifier;
    let mut specs = Vec::new();
    for chord in view_core::native::chords::desktop_chords() {
        specs.push(MappingSpec {
            feature: chord.feature,
            lhs: Cow::Borrowed(chord.lhs(DesktopModifier::Super)),
            verb: chord.verb,
            rhs: chord.rhs,
        });
        specs.push(MappingSpec {
            feature: chord.feature,
            lhs: Cow::Borrowed(chord.lhs(DesktopModifier::Alt)),
            verb: chord.verb,
            rhs: chord.rhs,
        });
    }
    let want = specs.len();
    assert_eq!(
        want,
        2 * view_core::native::chords::DESKTOP_CHORD_COUNT,
        "one super spelling and one alt spelling per chord"
    );

    engine.handle.register_mappings(&specs, channel).unwrap();
    let claimed = next_claims(&rx);
    let claimed_lhs: std::collections::BTreeSet<&str> =
        claimed.iter().map(|c| c.lhs.as_str()).collect();
    assert_eq!(
        claimed_lhs.len(),
        want,
        "every one of the {want} spellings must claim its own key: {claimed:?}"
    );
    for claim in &claimed {
        assert!(
            !claim.had_user_mapping,
            "a fresh session had nothing mapped under {}: {claimed:?}",
            claim.lhs
        );
    }

    let lhs_array = rmpv::Value::Array(
        specs
            .iter()
            .map(|s| rmpv::Value::from(s.lhs.as_ref()))
            .collect(),
    );
    let report = engine
        .handle
        .request(
            "nvim_exec_lua",
            vec![
                rmpv::Value::from(
                    "local lhs = ...\n\
                     local hits, forms = {}, {}\n\
                     for i, l in ipairs(lhs) do\n\
                       hits[i] = vim.fn.maparg(l, 'n') ~= ''\n\
                       local raw =\n\
                         vim.api.nvim_replace_termcodes(l, true, true, true)\n\
                       forms[i] = vim.fn.keytrans(raw)\n\
                     end\n\
                     return { hits, forms }",
                ),
                rmpv::Value::Array(vec![lhs_array]),
            ],
        )
        .expect("reading maparg and keytrans for all 92 spellings");
    let pair = report.as_array().expect("the chunk returns [hits, forms]");
    let hits = pair[0].as_array().expect("hits crosses as an array");
    let forms = pair[1].as_array().expect("forms crosses as an array");
    assert_eq!(hits.len(), want);
    assert!(
        hits.iter().all(|h| h.as_bool() == Some(true)),
        "every one of the {want} spellings must answer maparg: {hits:?}"
    );
    let distinct: std::collections::BTreeSet<&str> =
        forms.iter().filter_map(rmpv::Value::as_str).collect();
    assert_eq!(
        distinct.len(),
        want,
        "the {want} spellings must read {want} distinct keytrans forms, read {forms:?}"
    );
}
