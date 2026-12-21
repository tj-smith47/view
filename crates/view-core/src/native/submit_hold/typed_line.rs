//! The keys typed into a tracked `:` command line: what each does to the
//! line, and the arming of the hold when one submits it.

use super::{line_key, may_open, replace, submitted_line, Argument, LineKey, Typed};
use crate::model::Model;
use crate::msg::Effect;
use crate::native::keys::{modified, Modified};

/// The command-line half of [`fold_engine_key`](super::fold_engine_key).
pub(super) fn fold_line(model: &mut Model, notation: &str) -> Vec<Effect> {
    let hold = &mut model.submit_hold;
    // an Escape typed quickly before its key arrives as one Meta key, which
    // nvim runs as `<Esc>` and then the key: `<M-:>` opens a command line
    // from any mode, and any other one leaves the line being typed. nvim
    // reads an argument with mappings off, so there it stays one key.
    let argument_pending = matches!(
        hold.typed,
        Some(Typed::Unknown {
            argument: Some(_),
            ..
        })
    );
    if let Some(key) = crate::native::keys::escaped_key(notation).filter(|_| !argument_pending) {
        let next = (key == ":").then(|| Typed::Known(String::new()));
        match &mut hold.typed {
            // the `<Esc>` leaves the expression line, and the key is typed
            // into the line it returns to
            Some(Typed::Unknown {
                nested: nested @ Some(_),
                ..
            }) => {
                *nested = None;
                return fold_line(model, &key);
            }
            Some(_) => {
                hold.end_line(next);
            }
            None => hold.set_typed(next),
        }
        return Vec::new();
    }
    let Some(typed) = hold.typed.as_mut() else {
        if notation == ":" && may_open(model) {
            model
                .submit_hold
                .set_typed(Some(Typed::Known(String::new())));
        }
        return Vec::new();
    };
    if let Typed::Unknown { nested, argument } = typed {
        if let Some(of) = argument.take() {
            let taken = match (of, notation) {
                // these two change how the register is inserted and wait
                // for its name
                (Argument::Register, "<C-r>" | "<C-o>") => {
                    *argument = Some(Argument::Register);
                    true
                }
                (Argument::Register, "=") | (Argument::Backslash, "e") if nested.is_none() => {
                    *nested = Some(Box::new(Typed::Known(String::new())));
                    true
                }
                // an expression line refuses a second one inside it
                (Argument::Register, "=") => true,
                (Argument::Backslash, "<C-n>" | "<C-g>") => {
                    if nested.take().is_none() {
                        hold.end_line(None);
                    }
                    return Vec::new();
                }
                // the interrupt ends the line it was typed into, and the
                // register's reaches the line beneath an expression line too
                (of @ (Argument::Register | Argument::Digraph | Argument::DigraphSecond), key)
                    if line_key(key) == LineKey::Interrupt =>
                {
                    if of == Argument::Register || nested.take().is_none() {
                        hold.end_line(None);
                    }
                    return Vec::new();
                }
                (Argument::Digraph, key)
                    if line_key(key) != LineKey::Escape && !special_key(key) =>
                {
                    *argument = Some(Argument::DigraphSecond);
                    true
                }
                (of, _) => {
                    // whatever was inserted into an expression line is
                    // unknown to view
                    if let Some(line) = nested.as_deref_mut() {
                        *line = Typed::unknown();
                    }
                    of != Argument::Backslash
                }
            };
            if taken {
                return Vec::new();
            }
        }
        if let Some(line) = nested {
            // ending the expression line returns to the line beneath it
            let key = line_key(notation);
            if key.leaves() || key == LineKey::Submit {
                *nested = None;
            } else if let Some(of) = argument_of(notation) {
                *argument = Some(of);
            } else if line.edit(notation) {
                *nested = None;
            }
            return Vec::new();
        }
    }
    if let Some(of) = argument_of(notation) {
        *typed = Typed::Unknown {
            nested: None,
            argument: Some(of),
        };
        return Vec::new();
    }
    let key = line_key(notation);
    if key.leaves() {
        hold.end_line(None);
    } else if key == LineKey::Submit {
        let opened = hold.line_opened();
        let states = std::mem::take(&mut hold.states);
        let typed = hold.end_line(None);
        if let Some(line) = submitted_line(model, opened, typed.as_ref(), &states) {
            return replace::arm_submitted(model, line, opened);
        }
    } else if typed.edit(notation) {
        hold.end_line(None);
    } else {
        hold.note_edited();
        let opened = hold.line_opened();
        if let Some(line) = hold.submit_by_mapping() {
            return replace::arm_submitted(model, line, opened);
        }
    }
    Vec::new()
}

/// The argument `notation` makes the next command-line key.
fn argument_of(notation: &str) -> Option<Argument> {
    match notation {
        "<C-r>" => Some(Argument::Register),
        "<C-\\>" => Some(Argument::Backslash),
        "<C-v>" | "<C-q>" => Some(Argument::Literal),
        "<C-k>" => Some(Argument::Digraph),
        _ => None,
    }
}

/// Whether nvim reads `notation` as a special key, judged by its base key
/// with the modifiers set aside. A modified character is still a
/// character, and the keypad's character keys reach the command line as
/// their characters. `<C-@>` is `<Nul>`, and a shifted `<Tab>` is
/// `<S-Tab>`, both special.
fn special_key(notation: &str) -> bool {
    let Some(Modified {
        ctrl, shift, base, ..
    }) = modified(notation)
    else {
        return false;
    };
    let named = |names: &[&str]| names.iter().any(|name| base.eq_ignore_ascii_case(name));
    if base.chars().count() == 1 {
        return ctrl && base == "@";
    }
    if base.eq_ignore_ascii_case("Tab") {
        return shift;
    }
    let keypad = base
        .strip_prefix('k')
        .is_some_and(|key| key.len() == 1 && key.as_bytes()[0].is_ascii_digit())
        || named(&[
            "kPlus",
            "kMinus",
            "kMultiply",
            "kDivide",
            "kPoint",
            "kComma",
            "kEqual",
            "kEnter",
        ]);
    !(keypad || named(&["Space", "lt", "Bslash", "Bar", "CR", "NL", "Esc"]))
}
