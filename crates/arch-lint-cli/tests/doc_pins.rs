//! Release-tag pins in the docs must name the workspace version: issue #31.
//!
//! README.md and the docs show copy-paste lines that pin a release tag. Those
//! lines used to be typed by hand, so every release left them one version
//! behind. They are now generated: `make doc-pins` (run by `make
//! bump-version`) moves them to the workspace version, and this test, which
//! runs in CI and in the release workflow before a draft release is opened,
//! fails when one of them disagrees. This file is the only place that says
//! which lines count as a pin; CONTRIBUTING.md, the Makefile and the failure
//! message point here instead of restating it.
//!
//! # The rule
//!
//! - **Files**: `README.md` at the repository root, and every file directly
//!   inside `docs/` whose extension is `md` (no recursion). CHANGELOG.md is
//!   not looked at: it keeps old tags on purpose, as history.
//! - **Forms**: a pin is a substring of a line, one of
//!   - `uses: ynishi/arch-lint@arch-lint-v<version>` ([`PinForm::Action`])
//!   - `rev: arch-lint-v<version>` ([`PinForm::Hook`])
//! - **Version**: the characters after the prefix, as long as they are ASCII
//!   letters or digits, `.`, `-` or `+`, minus a trailing `.` (a sentence
//!   period). An occurrence whose version is empty or does not start with a
//!   digit (the `<version>` placeholder) is not a pin; later occurrences on
//!   the same line are still read.
//! - **History is not a pin**: a sentence that mentions an old tag without
//!   one of the prefixes above (for example "the first to ship the action was
//!   `arch-lint-v0.9.0`") matches nothing, so it is neither checked nor
//!   rewritten.
//!
//! Anything else (other file locations, other spellings such as a quoted
//! `rev`) is not seen. The check asserts that both forms are found at least
//! once, so a docs rewrite cannot silently turn the scan into a no-op.
//!
//! Both the check and the rewrite go through [`pins_in_line`]; nothing else
//! decides what a pin is.

use std::ops::Range;
use std::path::Path;

mod common;
use common::repo_root;

/// The workspace version. `arch-lint-cli` inherits it from `Cargo.toml`
/// (`version.workspace = true`), so this is the one source the docs follow.
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The two shapes of a copy-paste pin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PinForm {
    /// `uses: ynishi/arch-lint@arch-lint-v<version>` (GitHub Action).
    Action,
    /// `rev: arch-lint-v<version>` (pre-commit hook).
    Hook,
}

impl PinForm {
    const ALL: [PinForm; 2] = [PinForm::Action, PinForm::Hook];

    /// The text that comes right before the version.
    fn prefix(self) -> &'static str {
        match self {
            PinForm::Action => "uses: ynishi/arch-lint@arch-lint-v",
            PinForm::Hook => "rev: arch-lint-v",
        }
    }
}

/// One pin found in a line: its form, the version it names, and where that
/// version sits (byte range inside the line).
#[derive(Debug, PartialEq, Eq)]
struct Pin<'a> {
    form: PinForm,
    version: &'a str,
    range: Range<usize>,
}

fn is_version_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+')
}

/// Every pin in `line`, in the order they start. The single place that decides
/// what a pin is; see the module doc for the rule.
fn pins_in_line(line: &str) -> Vec<Pin<'_>> {
    let mut pins = Vec::new();
    for form in PinForm::ALL {
        let prefix = form.prefix();
        for (start, _) in line.match_indices(prefix) {
            let begin = start + prefix.len();
            let tail = &line[begin..];
            let len = tail
                .find(|c: char| !is_version_char(c))
                .unwrap_or(tail.len());
            // A trailing `.` is the end of a sentence, not part of the tag.
            let version = tail[..len].trim_end_matches('.');
            if !version.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                continue;
            }
            pins.push(Pin {
                form,
                version,
                range: begin..begin + version.len(),
            });
        }
    }
    pins.sort_by_key(|pin| pin.range.start);
    pins
}

/// Every pin in `text` with its 1-based line number.
fn scan(text: &str) -> Vec<(usize, Pin<'_>)> {
    text.lines()
        .enumerate()
        .flat_map(|(index, line)| {
            pins_in_line(line)
                .into_iter()
                .map(move |pin| (index + 1, pin))
        })
        .collect()
}

/// `text` with the version of every pin replaced by `version`. All other
/// bytes, line endings included, are kept, and applying it twice gives the
/// same result as applying it once.
fn rewrite(text: &str, version: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for segment in text.split_inclusive('\n') {
        let mut line = segment.to_owned();
        // Back to front, so an earlier range stays valid after a later one
        // changes length.
        for pin in pins_in_line(segment).into_iter().rev() {
            line.replace_range(pin.range, version);
        }
        out.push_str(&line);
    }
    out
}

/// A file that is searched for pins, with its path relative to the repository
/// root (what failure messages print).
struct DocFile {
    rel_path: String,
    text: String,
}

/// The files the rule covers: `README.md`, then `docs/*.md` by name.
fn doc_files(root: &Path) -> Vec<DocFile> {
    let mut rel_paths = vec!["README.md".to_owned()];

    let docs = root.join("docs");
    let entries = std::fs::read_dir(&docs).unwrap_or_else(|e| panic!("cannot read docs/: {e}"));
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.unwrap_or_else(|e| panic!("cannot read an entry of docs/: {e}"));
        let path = entry.path();
        // Exactly the extension `md`: a leftover `cli.md.doc-pins.tmp` from an
        // interrupted `make doc-pins` has the extension `tmp` and is skipped.
        if path.is_file() && path.extension().is_some_and(|ext| ext == "md") {
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    names.sort();
    rel_paths.extend(names.into_iter().map(|name| format!("docs/{name}")));

    rel_paths
        .into_iter()
        .map(|rel_path| {
            let text = std::fs::read_to_string(root.join(&rel_path))
                .unwrap_or_else(|e| panic!("cannot read {rel_path}: {e}"));
            DocFile { rel_path, text }
        })
        .collect()
}

/// Replaces `rel_path` under `root` with `body` in one step: the body goes to
/// a sibling temp file first and is renamed over the target, so a test reading
/// the same file at the same time sees the old text or the new text, never an
/// empty or half-written one.
fn replace_file(root: &Path, rel_path: &str, body: &str) {
    let target = root.join(rel_path);
    let mut tmp_name = target
        .file_name()
        .expect("doc file has a file name")
        .to_os_string();
    tmp_name.push(".doc-pins.tmp");
    let tmp = target.with_file_name(tmp_name);

    let result = std::fs::write(&tmp, body).and_then(|()| std::fs::rename(&tmp, &target));
    if let Err(e) = result {
        // Best effort: the original error is the one worth reporting.
        let _ = std::fs::remove_file(&tmp);
        panic!("cannot replace {rel_path}: {e}");
    }
}

#[test]
fn doc_pins_match_workspace_version() {
    let mut forms_seen = Vec::new();
    let mut stale = Vec::new();
    for file in doc_files(&repo_root()) {
        for (line_no, pin) in scan(&file.text) {
            forms_seen.push(pin.form);
            if pin.version != VERSION {
                stale.push(format!(
                    "{}:{line_no}: pins {}, workspace version is {VERSION}",
                    file.rel_path, pin.version
                ));
            }
        }
    }

    for form in PinForm::ALL {
        assert!(
            forms_seen.contains(&form),
            "no {form:?} pin found, so this check would see nothing; \
             the rule is the module doc of {}",
            file!()
        );
    }
    assert!(
        stale.is_empty(),
        "{}\nrun `make doc-pins`; the rule is the module doc of {}",
        stale.join("\n"),
        file!()
    );
}

#[test]
#[ignore = "rewrites README.md and docs/*.md; run through `make doc-pins`"]
fn write_doc_pins() {
    let root = repo_root();
    for file in doc_files(&root) {
        let rewritten = rewrite(&file.text, VERSION);
        if rewritten == file.text {
            continue;
        }
        replace_file(&root, &file.rel_path, &rewritten);
        eprintln!("rewrote {}", file.rel_path);
    }
}

// Lines below are quoted from the docs as they were when the rule was
// written, so the tests pin the rule to real text.
const README_ACTION: &str =
    "- **GitHub Action**: `uses: ynishi/arch-lint@arch-lint-v0.10.0` — installs";
const README_HISTORY: &str =
    "  for example `arch-lint-v0.9.0` — the first to ship the action and the";
const CLI_ACTION: &str = "      - uses: ynishi/arch-lint@arch-lint-v0.10.0";
const CLI_HISTORY: &str = "Pin a release tag, for example `arch-lint-v0.9.0` — the first to ship";
const CLI_PLACEHOLDER: &str =
    "Pin the tag to an actual release, not a floating major — `arch-lint-v<version>`";
const CLI_HOOK: &str = "    rev: arch-lint-v0.10.0";
const CLI_HISTORY_REV: &str =
    "Pin a release tag, for example `arch-lint-v0.9.0`, for `rev` — the same one";
const CONTRIBUTING_PLACEHOLDER: &str =
    "`.pre-commit-hooks.yaml` consumers (`rev: arch-lint-v<version>` in their";
const AFTER_PLACEHOLDER: &str = "`rev: arch-lint-v<version>` e.g. `rev: arch-lint-v0.11.0`";
const ACTION_AND_HOOK: &str =
    "`uses: ynishi/arch-lint@arch-lint-v0.10.0` and `rev: arch-lint-v0.10.0`";
const TWO_HOOKS: &str = "`rev: arch-lint-v0.9.0` / `rev: arch-lint-v0.10.0`";

fn forms_and_versions(line: &str) -> Vec<(PinForm, &str)> {
    pins_in_line(line)
        .into_iter()
        .map(|pin| (pin.form, pin.version))
        .collect()
}

#[test]
fn pins_in_line_reads_both_forms() {
    assert_eq!(
        forms_and_versions(README_ACTION),
        [(PinForm::Action, "0.10.0")]
    );
    assert_eq!(
        forms_and_versions(CLI_ACTION),
        [(PinForm::Action, "0.10.0")]
    );
    assert_eq!(forms_and_versions(CLI_HOOK), [(PinForm::Hook, "0.10.0")]);

    for line in [README_ACTION, CLI_ACTION, CLI_HOOK] {
        let pins = pins_in_line(line);
        assert_eq!(&line[pins[0].range.clone()], "0.10.0", "range of {line:?}");
    }
}

#[test]
fn pins_in_line_ignores_history_and_placeholders() {
    for line in [
        README_HISTORY,
        CLI_HISTORY,
        CLI_HISTORY_REV,
        CLI_PLACEHOLDER,
        CONTRIBUTING_PLACEHOLDER,
    ] {
        assert!(pins_in_line(line).is_empty(), "not a pin: {line:?}");
    }
}

#[test]
fn pins_in_line_trims_sentence_period() {
    assert_eq!(
        forms_and_versions("rev: arch-lint-v0.11.0."),
        [(PinForm::Hook, "0.11.0")]
    );
}

#[test]
fn scan_reports_one_based_line_numbers() {
    let text = "first\nrev: arch-lint-v0.11.0\nthird\n";
    let found: Vec<(usize, PinForm)> = scan(text)
        .into_iter()
        .map(|(line_no, pin)| (line_no, pin.form))
        .collect();
    assert_eq!(found, [(2, PinForm::Hook)]);
}

#[test]
fn pins_in_line_finds_pin_after_placeholder() {
    assert_eq!(
        forms_and_versions(AFTER_PLACEHOLDER),
        [(PinForm::Hook, "0.11.0")]
    );
}

#[test]
fn pins_in_line_finds_every_pin_on_a_line() {
    assert_eq!(
        forms_and_versions(ACTION_AND_HOOK),
        [(PinForm::Action, "0.10.0"), (PinForm::Hook, "0.10.0")]
    );
    assert_eq!(
        forms_and_versions(TWO_HOOKS),
        [(PinForm::Hook, "0.9.0"), (PinForm::Hook, "0.10.0")]
    );
}

/// Each pair is a line and what `rewrite(_, "0.11.0")` must make of it. The
/// expected side is written out by hand, not derived from the input.
fn rewrite_cases() -> Vec<(&'static str, &'static str)> {
    vec![
        (
            README_ACTION,
            "- **GitHub Action**: `uses: ynishi/arch-lint@arch-lint-v0.11.0` — installs",
        ),
        (README_HISTORY, README_HISTORY),
        (
            CLI_ACTION,
            "      - uses: ynishi/arch-lint@arch-lint-v0.11.0",
        ),
        (CLI_HISTORY, CLI_HISTORY),
        (CLI_PLACEHOLDER, CLI_PLACEHOLDER),
        (CLI_HOOK, "    rev: arch-lint-v0.11.0"),
        (CLI_HISTORY_REV, CLI_HISTORY_REV),
        (
            AFTER_PLACEHOLDER,
            "`rev: arch-lint-v<version>` e.g. `rev: arch-lint-v0.11.0`",
        ),
        (
            ACTION_AND_HOOK,
            "`uses: ynishi/arch-lint@arch-lint-v0.11.0` and `rev: arch-lint-v0.11.0`",
        ),
        (
            TWO_HOOKS,
            "`rev: arch-lint-v0.11.0` / `rev: arch-lint-v0.11.0`",
        ),
    ]
}

fn rewrite_input_and_expected() -> (String, String) {
    let cases = rewrite_cases();
    let input = cases
        .iter()
        .map(|(before, _)| format!("{before}\n"))
        .collect();
    let expected = cases
        .iter()
        .map(|(_, after)| format!("{after}\n"))
        .collect();
    (input, expected)
}

#[test]
fn rewrite_moves_only_pins() {
    let (input, expected) = rewrite_input_and_expected();
    assert_eq!(rewrite(&input, "0.11.0"), expected);
}

#[test]
fn rewrite_is_idempotent() {
    let (input, _) = rewrite_input_and_expected();
    let once = rewrite(&input, "0.11.0");
    assert_eq!(rewrite(&once, "0.11.0"), once);
}
