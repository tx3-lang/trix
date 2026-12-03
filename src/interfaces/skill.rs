//! Publisher-side validation of a protocol's consumption skill: the Markdown
//! file `[protocol].skill` points at, shipped as an
//! `application/tx3-skill+markdown` layer. The contract lives in
//! `design/006-protocol-skills.md`; only its machine-checkable parts are
//! enforced here.

use std::collections::BTreeSet;
use std::path::Path;

use serde::Deserialize;

use super::oci::SKILL_MAX_BYTES;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Frontmatter {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    license: Option<String>,
    #[serde(default)]
    revision: Option<i64>,
    #[serde(default)]
    dependencies: Vec<Dependency>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Dependency {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    required_for: Option<Vec<String>>,
}

/// Reads and validates the skill at `path` against the transactions the
/// publish's TII defines. Returns the file's bytes, unchanged, to attach as
/// the layer; any error names the file and the rule it breaks.
pub fn load(path: &Path, transactions: &BTreeSet<String>) -> miette::Result<Vec<u8>> {
    let fail = |rule: String| miette::miette!("`[protocol].skill` at '{}' {rule}", path.display());
    let bytes = std::fs::read(path).map_err(|e| fail(format!("cannot be read: {e}")))?;
    check(&bytes, transactions).map_err(fail)?;
    Ok(bytes)
}

/// The validation rules themselves, independent of the filesystem. The
/// error is a sentence fragment that follows the file name.
pub fn check(bytes: &[u8], transactions: &BTreeSet<String>) -> Result<(), String> {
    if bytes.len() > SKILL_MAX_BYTES {
        return Err(format!(
            "is {} bytes; the limit is {SKILL_MAX_BYTES} bytes",
            bytes.len()
        ));
    }
    let text = std::str::from_utf8(bytes).map_err(|e| format!("is not UTF-8: {e}"))?;
    let yaml = split_frontmatter(text).ok_or_else(|| {
        "must open with a `---` line, then YAML frontmatter and a closing `---` line".to_string()
    })?;
    let front: Frontmatter = serde_saphyr::from_str(yaml).map_err(|e| {
        let message = e.to_string();
        format!(
            "has invalid frontmatter: {}",
            message.split_whitespace().collect::<Vec<_>>().join(" ")
        )
    })?;

    let mut problems = Vec::new();
    match front.name.as_deref() {
        None => problems.push("frontmatter `name` is missing".to_string()),
        Some(name) if !valid_name(name) => problems.push(format!(
            "frontmatter `name` '{name}' must match ^[a-z][a-z0-9-]{{1,63}}$"
        )),
        Some(_) => {}
    }
    if front
        .description
        .as_deref()
        .is_none_or(|d| d.trim().is_empty())
    {
        problems.push("frontmatter `description` must not be empty".to_string());
    }
    match front.revision {
        None => problems.push("frontmatter `revision` is missing".to_string()),
        Some(r) if r < 1 => problems.push(format!("frontmatter `revision` {r} is below 1")),
        Some(_) => {}
    }
    for (index, dep) in front.dependencies.iter().enumerate() {
        let label = match dep.id.as_deref().filter(|id| !id.trim().is_empty()) {
            Some(id) => format!("dependency '{id}'"),
            None => {
                problems.push(format!("dependency #{} has no `id`", index + 1));
                format!("dependency #{}", index + 1)
            }
        };
        if dep
            .description
            .as_deref()
            .is_none_or(|d| d.trim().is_empty())
        {
            problems.push(format!("{label} has no `description`"));
        }
        match &dep.required_for {
            None => problems.push(format!("{label} has no `required_for`")),
            Some(txs) => {
                for tx in txs.iter().filter(|tx| !transactions.contains(*tx)) {
                    problems.push(format!(
                        "{label} is required for '{tx}', which the protocol's TII does not define"
                    ));
                }
            }
        }
    }

    if problems.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "breaks the skill contract: {}",
            problems.join("; ")
        ))
    }
}

/// `^[a-z][a-z0-9-]{1,63}$`, without pulling in a regex engine.
fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && (2..=64).contains(&name.len())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The YAML between the opening and closing `---` lines, or `None` when the
/// text does not open with frontmatter.
fn split_frontmatter(text: &str) -> Option<&str> {
    let opening = ["---\n", "---\r\n"]
        .into_iter()
        .find(|marker| text.starts_with(marker))?;
    let mut offset = opening.len();
    for line in text[offset..].split_inclusive('\n') {
        if line.trim_end_matches(['\n', '\r']) == "---" {
            return Some(&text[opening.len()..offset]);
        }
        offset += line.len();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID: &str = "---\n\
        name: transfer\n\
        description: Move ADA between two addresses; use when the user asks to send ADA.\n\
        license: Apache-2.0\n\
        revision: 1\n\
        dependencies:\n\
        \x20 - id: sender_address\n\
        \x20   description: The user's address.\n\
        \x20   required_for: [transfer]\n\
        ---\n\
        # Transfer\n\
        \n\
        Body with --- inside a line.\n";

    fn txs() -> BTreeSet<String> {
        BTreeSet::from(["transfer".to_string()])
    }

    fn rejects(text: &str, needle: &str) {
        let err = check(text.as_bytes(), &txs()).unwrap_err();
        assert!(err.contains(needle), "expected '{needle}' in: {err}");
    }

    #[test]
    fn accepts_a_skill_whose_dependency_names_a_real_transaction() {
        check(VALID.as_bytes(), &txs()).unwrap();
        check(VALID.replace('\n', "\r\n").as_bytes(), &txs()).unwrap();
    }

    #[test]
    fn dependencies_and_license_are_optional() {
        let head = "---\nname: transfer\ndescription: x; use when y.\nrevision: 3\n---\n";
        check(head.as_bytes(), &BTreeSet::new()).unwrap();
    }

    #[test]
    fn rejects_non_utf8() {
        let mut bytes = VALID.as_bytes().to_vec();
        bytes.push(0xFF);
        let err = check(&bytes, &txs()).unwrap_err();
        assert!(err.contains("not UTF-8"), "{err}");
    }

    #[test]
    fn rejects_oversize() {
        let big = format!("{VALID}{}", "a".repeat(SKILL_MAX_BYTES));
        rejects(&big, "the limit is 262144 bytes");
    }

    #[test]
    fn rejects_missing_or_unterminated_frontmatter() {
        for text in [
            "# Transfer\n",
            "",
            " ---\nname: x\n---\n",
            "---\nname: transfer\n",
        ] {
            rejects(text, "must open with a `---` line");
        }
    }

    #[test]
    fn rejects_unknown_keys() {
        rejects(
            &VALID.replace("revision: 1\n", "revision: 1\nnetwork: preprod\n"),
            "invalid frontmatter",
        );
        rejects(
            &VALID.replace(
                "required_for: [transfer]\n",
                "required_for: [transfer]\n    extra: 1\n",
            ),
            "invalid frontmatter",
        );
    }

    #[test]
    fn rejects_missing_or_malformed_name() {
        rejects(&VALID.replace("name: transfer\n", ""), "`name` is missing");
        for bad in ["Transfer", "1transfer", "t", "trans_fer", &"a".repeat(65)] {
            rejects(
                &VALID.replace("name: transfer\n", &format!("name: {bad}\n")),
                "must match",
            );
        }
    }

    #[test]
    fn rejects_empty_description() {
        let without = VALID.replace(
            "description: Move ADA between two addresses; use when the user asks to send ADA.\n",
            "",
        );
        rejects(&without, "`description` must not be empty");
        let empty = VALID.replace(
            "description: Move ADA between two addresses; use when the user asks to send ADA.\n",
            "description: \"  \"\n",
        );
        rejects(&empty, "`description` must not be empty");
    }

    #[test]
    fn rejects_missing_or_low_revision() {
        rejects(&VALID.replace("revision: 1\n", ""), "`revision` is missing");
        rejects(
            &VALID.replace("revision: 1\n", "revision: 0\n"),
            "`revision` 0 is below 1",
        );
        rejects(&VALID.replace("revision: 1\n", "revision: -2\n"), "below 1");
    }

    #[test]
    fn rejects_incomplete_dependencies() {
        rejects(
            &VALID.replace("  - id: sender_address\n    description", "  - description"),
            "dependency #1 has no `id`",
        );
        rejects(
            &VALID.replace("    description: The user's address.\n", ""),
            "dependency 'sender_address' has no `description`",
        );
        rejects(
            &VALID.replace("    required_for: [transfer]\n", ""),
            "dependency 'sender_address' has no `required_for`",
        );
    }

    #[test]
    fn rejects_dependency_on_an_unknown_transaction() {
        rejects(
            &VALID.replace("required_for: [transfer]", "required_for: [transfer, swap]"),
            "required for 'swap', which the protocol's TII does not define",
        );
    }

    #[test]
    fn rejects_an_unreadable_file_naming_it() {
        let path = std::env::temp_dir()
            .join("trix-skill-test-missing")
            .join("SKILL.md");
        let err = load(&path, &txs()).unwrap_err().to_string();
        assert!(
            err.contains(&path.display().to_string()),
            "path missing in: {err}"
        );
        assert!(err.contains("cannot be read"), "rule missing in: {err}");
    }
}
