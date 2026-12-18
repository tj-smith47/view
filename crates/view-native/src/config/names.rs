//! The names a `view.toml` may write, and the ones a file wrote that no
//! loader reads.
//!
//! Every table and key comes from the key registry ([`super::keys()`]), which
//! carries the `[ai]` rows the sibling crate parses as well. A typed loader
//! skips a name it does not know, so this walk is the one place a wrong name
//! is found, and the rest of the file applies around it.

use super::keys;

/// A name a `view.toml` wrote that no table or key of this build reads.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownName {
    /// The name as the file placed it: `[natve]`, `[keys] lgo`, or `colour`
    /// for a key written above every table.
    pub name: String,
    /// The closest name view reads at the same place, written the same way,
    /// when one is close enough to be the one meant.
    pub nearest: Option<String>,
}

impl UnknownName {
    /// The name, followed by the closest known one when there is one.
    #[must_use]
    pub fn phrase(&self) -> String {
        match &self.nearest {
            Some(nearest) => format!("{} (did you mean {nearest}?)", self.name),
            None => self.name.clone(),
        }
    }
}

/// How many unknown names the notice spells out before it counts the rest.
const NOTICE_NAMES: usize = 3;

/// The notice the file at `file` owes for naming `unknown`, or `None` when
/// it named nothing view does not read. The first few are named and the
/// rest counted, since `view doctor config` lists every one.
#[must_use]
pub fn unknown_names_notice(unknown: &[UnknownName], file: &str) -> Option<String> {
    let names: Vec<String> = unknown
        .iter()
        .take(NOTICE_NAMES)
        .map(UnknownName::phrase)
        .collect();
    let list = match (
        names.split_last(),
        unknown.len().saturating_sub(NOTICE_NAMES),
    ) {
        (None, _) => return None,
        (Some((last, [])), _) => last.clone(),
        (Some((last, rest)), 0) => format!("{} and {last}", rest.join(", ")),
        (Some(_), more) => {
            format!(
                "{} and {more} more; view doctor config lists them",
                names.join(", ")
            )
        }
    };
    Some(if unknown.len() == 1 {
        format!(
            "A name in {file} is one view does not read, so view skipped it: {list}. The rest \
             of the file applies. Correct or remove that name in {file}."
        )
    } else {
        format!(
            "{} names in {file} are ones view does not read, so view skipped them: {list}. The \
             rest of the file applies. Correct or remove those names in {file}.",
            unknown.len()
        )
    })
}

/// Every name `doc` writes that the registry does not know, in name order.
pub(super) fn unknown_names(doc: &toml::Table) -> Vec<UnknownName> {
    let mut found = Vec::new();
    walk(doc, "", &mut found);
    found
}

/// The registry's answer for one name at `path`: a key, a table (or the
/// parent of one), or nothing.
enum Known {
    Key,
    Table,
    Neither,
}

fn known(path: &str) -> Known {
    let prefix = format!("{path}.");
    let rows = keys();
    if rows
        .iter()
        .any(|row| format!("{}.{}", row.table, row.key) == path)
    {
        return Known::Key;
    }
    if rows
        .iter()
        .any(|row| row.table == path || row.table.starts_with(&prefix))
    {
        return Known::Table;
    }
    Known::Neither
}

/// The names the registry knows directly under `table`, `""` being the
/// file's root: its keys and the tables nested in it.
fn names_under(table: &str) -> Vec<String> {
    let mut names = Vec::new();
    for row in keys() {
        if row.table == table {
            names.push(row.key.to_owned());
        }
        let rest = if table.is_empty() {
            Some(row.table)
        } else {
            row.table
                .strip_prefix(table)
                .and_then(|rest| rest.strip_prefix('.'))
        };
        if let Some(child) = rest.and_then(|rest| rest.split('.').next()) {
            names.push(child.to_owned());
        }
    }
    names.sort_unstable();
    names.dedup();
    names
}

fn walk(table: &toml::Table, prefix: &str, found: &mut Vec<UnknownName>) {
    for (name, value) in table {
        let path = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}.{name}")
        };
        match known(&path) {
            // a key's value is the loader's to read, a table in it included
            Known::Key => {}
            Known::Table => {
                if let toml::Value::Table(inner) = value {
                    walk(inner, &path, found);
                }
            }
            Known::Neither => {
                let nearest = nearest(name, &names_under(prefix))
                    .map(|nearest| spelled(prefix, &nearest, value));
                found.push(UnknownName {
                    name: spelled(prefix, name, value),
                    nearest,
                });
            }
        }
    }
}

/// `name` under `prefix`, holding `value`, the way a reader finds it in the
/// file: a table as its header, an array of tables as its `[[...]]` header,
/// a key after the header of its table.
fn spelled(prefix: &str, name: &str, value: &toml::Value) -> String {
    let path = if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}.{name}")
    };
    let tables = value
        .as_array()
        .is_some_and(|items| !items.is_empty() && items.iter().all(toml::Value::is_table));
    match (value.is_table(), tables) {
        (true, _) => format!("[{path}]"),
        (false, true) => format!("[[{path}]]"),
        _ if prefix.is_empty() => name.to_owned(),
        _ => format!("[{prefix}] {name}"),
    }
}

/// The candidate closest to `name`, when it differs by case alone or by at
/// most two edits and fewer edits than `name` has characters.
fn nearest(name: &str, candidates: &[String]) -> Option<String> {
    let lower = name.to_lowercase();
    candidates
        .iter()
        .map(|candidate| (edits(&lower, candidate), candidate))
        .filter(|(distance, _)| *distance <= 2 && *distance < name.chars().count())
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, candidate)| candidate.clone())
}

/// The Levenshtein distance between `a` and `b`, counted in characters.
pub fn edits(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = (diagonal + usize::from(ca != *cb))
                .min(above + 1)
                .min(row[j] + 1);
            diagonal = above;
        }
    }
    row[b.len()]
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn found(text: &str) -> Vec<String> {
        unknown_names(&toml::from_str(text).unwrap())
            .iter()
            .map(UnknownName::phrase)
            .collect()
    }

    #[test]
    fn a_wrong_name_is_found_at_every_level_with_the_closest_known_one() {
        assert_eq!(
            found(
                "colour = 1\n[natve]\npicker = false\n[UI]\ntier = \"full\"\n\
                 [native]\npickr = false\n[keys]\nlgo = \"<leader>x\"\n\
                 [keys.desktop]\nwindow_zom = \"<M-z>\"\n[ai]\nenabeld = true\n\
                 [ai.reviw]\nopen_target = \"split\"\n[ui.surfaces.tre]\nsize = 1\n"
            ),
            [
                "[UI] (did you mean [ui]?)",
                "[ai] enabeld (did you mean [ai] enabled?)",
                "[ai.reviw] (did you mean [ai.review]?)",
                "colour",
                "[keys.desktop] window_zom (did you mean [keys.desktop] window_zoom?)",
                "[keys] lgo",
                "[native] pickr (did you mean [native] picker?)",
                "[natve] (did you mean [native]?)",
                "[ui.surfaces.tre] (did you mean [ui.surfaces.tree]?)",
            ]
        );
    }

    #[test]
    fn an_array_of_tables_is_written_with_its_double_brackets() {
        assert_eq!(
            found("[[natve]]\npicker = false\n[[keys.zzz]]\na = 1\n"),
            ["[[keys.zzz]]", "[[natve]] (did you mean [[native]]?)"]
        );
    }

    #[test]
    fn every_registry_key_and_table_is_a_known_name() {
        let mut doc = toml::Table::new();
        for row in keys() {
            let mut node = &mut doc;
            for part in row.table.split('.') {
                node = node
                    .entry(part)
                    .or_insert_with(|| toml::Value::Table(toml::Table::new()))
                    .as_table_mut()
                    .unwrap();
            }
            node.insert(row.key.to_owned(), toml::Value::Integer(0));
        }
        assert_eq!(unknown_names(&doc), []);
    }

    #[test]
    fn the_shipped_example_names_nothing_view_skips() {
        let example: toml::Table =
            toml::from_str(include_str!("../../../../view.toml.example")).unwrap();
        assert_eq!(unknown_names(&example), []);
    }

    #[test]
    fn a_key_holding_a_table_is_left_to_its_loader() {
        assert_eq!(
            found("[ui]\ntile_titles = { anything = 1 }\n"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn the_notice_names_the_file_and_the_first_few_names_and_counts_the_rest() {
        let name = |name: &str, nearest: Option<&str>| UnknownName {
            name: name.to_owned(),
            nearest: nearest.map(str::to_owned),
        };
        let file = "/home/ada/other.toml";
        assert_eq!(
            unknown_names_notice(&[name("[natve]", Some("[native]"))], file).unwrap(),
            "A name in /home/ada/other.toml is one view does not read, so view skipped it: \
             [natve] (did you mean [native]?). The rest of the file applies. Correct or remove \
             that name in /home/ada/other.toml."
        );
        let two = [name("a", None), name("b", None)];
        assert!(unknown_names_notice(&two, file).unwrap().starts_with(
            "2 names in /home/ada/other.toml are ones view does not read, so view \
                          skipped them: a and b. "
        ));
        let many: Vec<UnknownName> = (0..9).map(|i| name(&format!("k{i}"), None)).collect();
        assert!(unknown_names_notice(&many, file).unwrap().contains(
            "skipped them: k0, k1, k2 and 6 more; view doctor config lists them. The rest"
        ));
        assert_eq!(unknown_names_notice(&[], file), None);
    }
}
