//! Decodes `toolCall.locations` on a `session/request_permission` into the
//! files and lines the question is about, per the `ToolCallLocation` shape
//! pinned in `docs/acp-v1-wire-capture.md`.

use std::path::{Component, Path};

use serde_json::Value;
use view_core::native::ai_event::AgentLocation;

/// The most locations one question carries. An agent names the file it is
/// about first, and a list past this is input no person reads.
pub(crate) const MAX_LOCATIONS: usize = 16;

/// The longest path a location keeps, in bytes: Linux's `PATH_MAX`, and
/// past macOS's, so no file on either has a longer path to open.
pub(crate) const MAX_PATH_BYTES: usize = 4096;

/// The locations `tool_call` names, in its order, at most [`MAX_LOCATIONS`].
///
/// An entry is dropped when its `path` is not a string, is not absolute,
/// names a device or a share other than the one `root` is on (see
/// [`view_core::path::is_on_root_volume`]), holds a control character, is
/// longer than [`MAX_PATH_BYTES`], or climbs with a `..` component: ACP
/// paths are absolute, opening another share or a device reaches another
/// host or the device, the path is printed in the agent list and in a
/// message, where a newline or an escape would break the line or reach the
/// terminal, and a path that climbs names a file other than the one it
/// spells.
/// A `line` that is not a whole number from 1 to `u32::MAX` leaves the path
/// without a line.
pub(crate) fn decode_locations(tool_call: Option<&Value>, root: &Path) -> Vec<AgentLocation> {
    tool_call
        .and_then(|call| call.get("locations"))
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|raw| location(raw, root))
                .take(MAX_LOCATIONS)
                .collect()
        })
        .unwrap_or_default()
}

fn location(raw: &Value, root: &Path) -> Option<AgentLocation> {
    let spelled = raw.get("path")?.as_str()?;
    let path = Path::new(spelled);
    if spelled.contains(char::is_control)
        || spelled.len() > MAX_PATH_BYTES
        || !view_core::path::is_on_root_volume(path, root)
        || path.components().any(|part| part == Component::ParentDir)
    {
        return None;
    }
    let line = raw
        .get("line")
        .and_then(Value::as_u64)
        .and_then(|line| u32::try_from(line).ok())
        .filter(|&line| line > 0);
    Some(AgentLocation {
        path: path.to_path_buf(),
        line,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    /// An absolute path under a root no test creates: the decoder reads
    /// the spelling and never the disk.
    fn absolute(name: &str) -> PathBuf {
        let root = if cfg!(windows) { r"C:\view" } else { "/view" };
        PathBuf::from(root).join(name)
    }

    fn text(path: &std::path::Path) -> String {
        path.to_string_lossy().into_owned()
    }

    fn decode(locations: Value) -> Vec<AgentLocation> {
        decode_under(locations, &absolute(""))
    }

    fn decode_under(locations: Value, root: &Path) -> Vec<AgentLocation> {
        decode_locations(
            Some(&json!({ "toolCallId": "c", "locations": locations })),
            root,
        )
    }

    #[test]
    fn a_location_with_a_line_keeps_both() {
        let path = absolute("a.rs");
        assert_eq!(
            decode(json!([{ "path": text(&path), "line": 42 }])),
            [AgentLocation {
                path,
                line: Some(42)
            }]
        );
    }

    #[test]
    fn a_location_without_a_line_keeps_the_path() {
        let path = absolute("a.rs");
        assert_eq!(
            decode(json!([{ "path": text(&path) }])),
            [AgentLocation { path, line: None }]
        );
    }

    #[test]
    fn a_relative_location_is_dropped() {
        let kept = absolute("b.rs");
        assert_eq!(
            decode(json!([{ "path": "src/a.rs", "line": 3 }, { "path": text(&kept) }])),
            [AgentLocation {
                path: kept,
                line: None
            }]
        );
    }

    /// A device, or a share other than the root's, names no file the
    /// session reaches, and opening one reaches another host or a device.
    /// A drive path, and a path on the root's own share, is kept.
    #[cfg(windows)]
    #[test]
    fn a_device_or_foreign_share_location_is_dropped() {
        use view_test_support::{
            WINDOWS_DEVICE_PATHS, WINDOWS_DRIVE_PATHS, WINDOWS_OTHER_SHARE_PATHS,
            WINDOWS_SHARE_PATHS, WINDOWS_SHARE_ROOT,
        };
        let share_root = Path::new(WINDOWS_SHARE_ROOT);
        for device in WINDOWS_DEVICE_PATHS {
            for spelled in [device.to_owned(), device.replace('\\', "/")] {
                let entry = json!([{ "path": spelled, "line": 3 }]);
                assert!(decode_under(entry, share_root).is_empty(), "{spelled:?}");
            }
        }
        for other in WINDOWS_OTHER_SHARE_PATHS {
            assert!(
                decode_under(json!([{ "path": other }]), share_root).is_empty(),
                "{other:?}"
            );
        }
        for share in WINDOWS_SHARE_PATHS {
            assert!(decode(json!([{ "path": share }])).is_empty(), "{share:?}");
            assert_eq!(
                decode_under(json!([{ "path": share }]), share_root).len(),
                1,
                "{share:?}"
            );
        }
        for drive in WINDOWS_DRIVE_PATHS {
            assert_eq!(
                decode_under(json!([{ "path": drive }]), share_root).len(),
                1,
                "{drive:?}"
            );
        }
    }

    #[test]
    fn a_location_that_climbs_is_dropped() {
        let climbs = absolute("..").join("a.rs");
        assert!(climbs.is_absolute());
        assert!(decode(json!([{ "path": text(&climbs), "line": 3 }])).is_empty());
    }

    #[test]
    fn a_location_whose_path_holds_a_nul_is_dropped() {
        let nul = format!("{}\0b", text(&absolute("a")));
        assert!(decode(json!([{ "path": nul, "line": 3 }])).is_empty());
    }

    #[test]
    fn a_location_whose_path_holds_a_control_character_is_dropped() {
        for control in ['\n', '\r', '\t', '\u{1b}', '\u{7f}', '\u{85}'] {
            let spelled = format!("{}{control}b.rs", text(&absolute("a")));
            assert!(
                decode(json!([{ "path": spelled, "line": 3 }])).is_empty(),
                "{control:?}"
            );
        }
    }

    #[test]
    fn a_location_whose_path_is_longer_than_the_bound_is_dropped() {
        let at = |bytes: usize| {
            let stem = text(&absolute(""));
            format!("{stem}{}", "a".repeat(bytes - stem.len()))
        };
        assert_eq!(decode(json!([{ "path": at(MAX_PATH_BYTES) }])).len(), 1);
        assert!(decode(json!([{ "path": at(MAX_PATH_BYTES + 1) }])).is_empty());
    }

    #[test]
    fn two_dots_inside_a_file_name_do_not_climb() {
        let path = absolute("a..rs");
        assert_eq!(
            decode(json!([{ "path": text(&path) }])),
            [AgentLocation { path, line: None }]
        );
    }

    #[test]
    fn a_location_whose_path_is_not_a_string_is_dropped() {
        let kept = absolute("b.rs");
        assert_eq!(
            decode(json!([
                { "path": 7, "line": 3 },
                { "line": 3 },
                "not an object",
                { "path": text(&kept), "line": 1 }
            ])),
            [AgentLocation {
                path: kept,
                line: Some(1)
            }]
        );
    }

    #[test]
    fn a_line_outside_one_to_u32_max_leaves_the_path_without_a_line() {
        let path = absolute("a.rs");
        for line in [
            json!(0),
            json!(-4),
            json!(u64::from(u32::MAX) + 1),
            json!(u64::from(u32::MAX) + 2),
            json!(1.5),
            json!("42"),
            json!(null),
        ] {
            assert_eq!(
                decode(json!([{ "path": text(&path), "line": line }])),
                [AgentLocation {
                    path: path.clone(),
                    line: None
                }],
                "line {line}"
            );
        }
        assert_eq!(
            decode(json!([{ "path": text(&path), "line": u32::MAX }])),
            [AgentLocation {
                path,
                line: Some(u32::MAX)
            }]
        );
    }

    #[test]
    fn a_long_list_keeps_its_first_entries_up_to_the_bound() {
        let entries: Vec<Value> = (1..=5000)
            .map(|line| json!({ "path": text(&absolute("a.rs")), "line": line }))
            .collect();
        let decoded = decode(Value::Array(entries));
        assert_eq!(decoded.len(), MAX_LOCATIONS);
        assert_eq!(decoded[0].line, Some(1));
        assert_eq!(decoded[MAX_LOCATIONS - 1].line, Some(16));
    }

    #[test]
    fn dropped_entries_do_not_count_against_the_bound() {
        let mut entries = vec![json!({ "path": "relative.rs" }); MAX_LOCATIONS];
        entries.push(json!({ "path": text(&absolute("a.rs")) }));
        assert_eq!(decode(Value::Array(entries)).len(), 1);
    }

    #[test]
    fn no_locations_or_a_list_of_another_type_decodes_to_none() {
        let root = absolute("");
        assert!(decode_locations(None, &root).is_empty());
        assert!(decode_locations(Some(&json!({ "toolCallId": "c" })), &root).is_empty());
        assert!(decode(json!(null)).is_empty());
        assert!(decode(json!({ "path": text(&absolute("a.rs")) })).is_empty());
        assert!(decode(json!("a.rs")).is_empty());
    }
}
