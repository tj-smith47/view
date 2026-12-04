//! Every nvim a test drives in place of view's own Lua makes the calls view's
//! Lua makes.
//!
//! A test that installs its own copy of a production hook (a `VimLeavePre`
//! announcement, a bridge event, a mapping's invoke) asserts what view does
//! with that call. Once production's call changes and the copy does not, the
//! test asserts the handling of a call no real editor sends, and stays
//! passing. Two copies of the `VimLeavePre` announcement had lost both of
//! production's arguments, one of them its request as well.
//!
//! The walk reads every `rpcnotify` and `rpcrequest` that names a `view_*`
//! method in test code, and every one in production code. A test call passes
//! when production makes a call of the same kind to the same method with as
//! many arguments, the event name included where both write one as a
//! literal. A call a test can share is shared instead: the announcement is
//! `view_engine::nvim_api::LEAVE_CALL`, which the walk does not see.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

/// One `vim.rpcnotify` or `vim.rpcrequest` as written in a Lua string.
#[derive(Debug, Clone, PartialEq)]
struct LuaCall {
    kind: &'static str,
    method: String,
    /// The arguments after the method, trimmed.
    rest: Vec<String>,
}

impl LuaCall {
    fn event(&self) -> Option<&str> {
        self.rest
            .first()
            .map(String::as_str)
            .filter(|arg| arg.starts_with('\''))
    }
}

#[test]
fn every_stand_in_call_matches_the_one_production_makes() {
    let sources = common::workspace_test_sources();
    let production: Vec<LuaCall> = sources
        .iter()
        .filter(|(name, _)| name.contains("/src/"))
        .flat_map(|(name, _)| {
            let whole = common::whole_source(name);
            let code = view_test_support::rust_source::without_test_modules(&whole);
            lua_calls(&code).into_iter().map(|(_, call)| call)
        })
        .collect();
    assert!(
        production.len() > 20,
        "the walk found only {} production calls",
        production.len()
    );
    let mut checked = 0;
    let mut drifted = Vec::new();
    for (name, text) in &sources {
        for (at, call) in lua_calls(text) {
            checked += 1;
            let same_method: Vec<&LuaCall> = production
                .iter()
                .filter(|p| p.kind == call.kind && p.method == call.method)
                .collect();
            let event_known = same_method.iter().any(|p| p.event() == call.event());
            let matches = same_method.iter().any(|p| {
                p.rest.len() == call.rest.len() && (!event_known || p.event() == call.event())
            });
            if !matches {
                let line = text[..at].matches('\n').count() + 1;
                drifted.push(format!(
                    "{name}:{line}: {} '{}' with {:?}; production: {:?}",
                    call.kind, call.method, call.rest, same_method
                ));
            }
        }
    }
    assert!(checked > 2, "the walk found only {checked} test calls");
    assert!(
        drifted.is_empty(),
        "a test's nvim makes a call production no longer makes, so the test \
         asserts how view handles a call no editor sends; make the call \
         production's, or share production's text:\n{}",
        drifted.join("\n")
    );
}

/// Every Lua call to a `view_*` method in `text`, at its offset. A call
/// whose argument list leaves the Rust string it starts in is skipped.
fn lua_calls(text: &str) -> Vec<(usize, LuaCall)> {
    let mut calls = Vec::new();
    for kind in ["rpcnotify", "rpcrequest"] {
        for (at, _) in text.match_indices(kind) {
            let after = text[at + kind.len()..].trim_start();
            if !(after.starts_with(',') || after.starts_with('(')) {
                continue;
            }
            let Some(args) = lua_args(&after[1..]) else {
                continue;
            };
            let Some(method) = args
                .get(1)
                .and_then(|m| m.strip_prefix("'view_"))
                .and_then(|m| m.strip_suffix('\''))
            else {
                continue;
            };
            calls.push((
                at,
                LuaCall {
                    kind,
                    method: format!("view_{method}"),
                    rest: args[2..].to_vec(),
                },
            ));
        }
    }
    calls.sort_by_key(|(at, _)| *at);
    calls
}

/// The comma-separated arguments up to the bracket closing the list `text`
/// opens, with each Rust line continuation removed, or `None` where the Rust
/// string ends first.
fn lua_args(text: &str) -> Option<Vec<String>> {
    let mut args = vec![String::new()];
    let mut depth = 0usize;
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'\n') => {
                while chars.peek().is_some_and(|c| c.is_whitespace()) {
                    chars.next();
                }
                args.last_mut()?.push(' ');
                continue;
            }
            '"' => return None,
            '\'' => quoted = !quoted,
            '(' | '[' | '{' if !quoted => depth += 1,
            ')' | ']' | '}' if !quoted && depth == 0 => {
                return Some(args.into_iter().map(|a| a.trim().to_owned()).collect());
            }
            ')' | ']' | '}' if !quoted => depth -= 1,
            ',' if !quoted && depth == 0 => {
                args.push(String::new());
                continue;
            }
            _ => {}
        }
        args.last_mut()?.push(c);
    }
    None
}
