use std::fs;
use std::path::Path;

use walkdir::WalkDir;

const ALLOWED_FS_WRITER_PATHS: &[&str] =
    &["src/stages/execute/writer.rs", "src/io/artifact_writer.rs"];

#[derive(Debug, Clone, PartialEq, Eq)]
struct AuditViolation {
    rel_path: String,
    rule: &'static str,
    detail: String,
}

const FORBIDDEN_FS_PATTERNS: &[(&str, &str)] = &[
    ("File", "create"),
    ("File", "create_new"),
    ("File", "options"),
    ("fs", "write"),
    ("fs", "copy"),
    ("fs", "rename"),
    ("fs", "remove_file"),
    ("fs", "remove_dir"),
    ("fs", "remove_dir_all"),
    ("fs", "create_dir"),
    ("fs", "create_dir_all"),
    ("fs", "hard_link"),
    ("fs", "soft_link"),
    ("fs", "set_permissions"),
    ("fs", "DirBuilder"),
];

const FORBIDDEN_FS_GROUPED_IMPORTS: &[&str] = &[
    "write",
    "copy",
    "rename",
    "remove_file",
    "remove_dir",
    "remove_dir_all",
    "create_dir",
    "create_dir_all",
    "hard_link",
    "soft_link",
    "set_permissions",
    "DirBuilder",
    "symlink",
    "symlink_file",
    "symlink_dir",
];

const FORBIDDEN_SYMLINK_CALLS: &[&str] = &["symlink", "symlink_file", "symlink_dir"];

const FORBIDDEN_OPEN_OPTION_METHODS: &[&str] =
    &["write", "create", "create_new", "append", "truncate"];

const FORBIDDEN_LOFTY_METHODS: &[&str] = &[
    "save_to",
    "save_to_path",
    "write_to",
    "remove_from",
    "remove_from_path",
];

fn audit_source(rel_path: &str, source: &str) -> Vec<AuditViolation> {
    let stripped = strip_comments_and_strings(source);
    let prod_only = strip_cfg_test_items(&stripped);
    let mut violations = Vec::new();

    // 1. Forbidden lofty tag-mutation APIs anywhere in production src/.
    for method in FORBIDDEN_LOFTY_METHODS {
        if contains_callable_ident(&prod_only, method) {
            violations.push(AuditViolation {
                rel_path: rel_path.to_string(),
                rule: "no-lofty-tag-write",
                detail: format!("found forbidden tag-mutation call '{method}(...)'"),
            });
        }
    }

    // 2. Forbidden filesystem-mutating APIs outside designated writer modules.
    if !ALLOWED_FS_WRITER_PATHS.contains(&rel_path) {
        for (qualifier, method) in FORBIDDEN_FS_PATTERNS {
            if contains_qualified_call(&prod_only, qualifier, method) {
                violations.push(AuditViolation {
                    rel_path: rel_path.to_string(),
                    rule: "no-fs-write-outside-writers",
                    detail: format!("found forbidden filesystem mutation '{qualifier}::{method}'"),
                });
            }
        }

        if contains_ident(&prod_only, "DirBuilder") {
            violations.push(AuditViolation {
                rel_path: rel_path.to_string(),
                rule: "no-fs-write-outside-writers",
                detail: "found forbidden directory builder 'DirBuilder'".to_string(),
            });
        }

        for helper in FORBIDDEN_SYMLINK_CALLS {
            if contains_callable_ident(&prod_only, helper) {
                violations.push(AuditViolation {
                    rel_path: rel_path.to_string(),
                    rule: "no-fs-write-outside-writers",
                    detail: format!("found forbidden symlink mutation '{helper}(...)'"),
                });
            }
        }

        for detail in find_forbidden_fs_imports(&prod_only) {
            violations.push(AuditViolation {
                rel_path: rel_path.to_string(),
                rule: "no-fs-write-import-outside-writers",
                detail,
            });
        }

        if contains_ident(&prod_only, "OpenOptions") {
            for method in FORBIDDEN_OPEN_OPTION_METHODS {
                if contains_dot_call(&prod_only, method) {
                    violations.push(AuditViolation {
                        rel_path: rel_path.to_string(),
                        rule: "no-open-options-write-outside-writers",
                        detail: format!("found OpenOptions with mutating method '.{method}(...)'"),
                    });
                }
            }
        }
    }

    violations
}

/// Detects grouped or glob imports from `fs::{...}` / `fs::*` that pull
/// filesystem-mutating helpers into scope without a `fs::` call prefix.
fn find_forbidden_fs_imports(code: &str) -> Vec<String> {
    let bytes = code.as_bytes();
    let mut findings = Vec::new();
    let mut start = 0;

    while let Some(pos) = code[start..].find("fs") {
        let abs = start + pos;
        let end = abs + 2;
        let before_ok = abs == 0 || !is_ident_byte(bytes[abs - 1]);
        let after_ok = end == bytes.len() || !is_ident_byte(bytes[end]);
        if before_ok && after_ok {
            let rest = code[end..].trim_start();
            if let Some(after_colons) = rest.strip_prefix("::") {
                let after_colons = after_colons.trim_start();
                if after_colons.starts_with('*') {
                    findings.push("found forbidden glob import 'fs::*'".to_string());
                } else if let Some(brace_body) = extract_brace_group(after_colons) {
                    for forbidden in FORBIDDEN_FS_GROUPED_IMPORTS {
                        if contains_ident(brace_body, forbidden) {
                            findings.push(format!(
                                "found forbidden grouped import 'fs::{{..., {forbidden}, ...}}'"
                            ));
                        }
                    }
                }
            }
        }
        start = abs + 1;
    }

    findings
}

fn extract_brace_group(s: &str) -> Option<&str> {
    let bytes = s.as_bytes();
    if bytes.first().copied() != Some(b'{') {
        return None;
    }
    let mut depth = 0usize;
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'{' {
            depth += 1;
        } else if b == b'}' {
            depth -= 1;
            if depth == 0 {
                return Some(&s[1..idx]);
            }
        }
    }
    None
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn contains_ident(code: &str, ident: &str) -> bool {
    let bytes = code.as_bytes();
    let needle = ident.as_bytes();
    let mut start = 0;
    while let Some(pos) = code[start..].find(ident) {
        let abs = start + pos;
        let end = abs + needle.len();
        let before_ok = abs == 0 || !is_ident_byte(bytes[abs - 1]);
        let after_ok = end == bytes.len() || !is_ident_byte(bytes[end]);
        if before_ok && after_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

fn contains_callable_ident(code: &str, ident: &str) -> bool {
    let bytes = code.as_bytes();
    let needle = ident.as_bytes();
    let mut start = 0;
    while let Some(pos) = code[start..].find(ident) {
        let abs = start + pos;
        let end = abs + needle.len();
        let before_ok = abs == 0 || !is_ident_byte(bytes[abs - 1]);
        let after_ok = end == bytes.len() || !is_ident_byte(bytes[end]);
        if before_ok && after_ok {
            let rest = code[end..].trim_start();
            if rest.starts_with('(') || rest.starts_with("::<") {
                return true;
            }
        }
        start = abs + 1;
    }
    false
}

fn contains_dot_call(code: &str, method: &str) -> bool {
    let bytes = code.as_bytes();
    let needle = method.as_bytes();
    let mut start = 0;
    while let Some(pos) = code[start..].find(method) {
        let abs = start + pos;
        let end = abs + needle.len();
        let before_ok = abs == 0 || !is_ident_byte(bytes[abs - 1]);
        let after_ok = end == bytes.len() || !is_ident_byte(bytes[end]);
        if before_ok && after_ok {
            let before_trimmed = code[..abs].trim_end();
            let after_trimmed = code[end..].trim_start();
            if before_trimmed.ends_with('.')
                && (after_trimmed.starts_with('(') || after_trimmed.starts_with("::<"))
            {
                return true;
            }
        }
        start = abs + 1;
    }
    false
}

fn contains_qualified_call(code: &str, qualifier: &str, method: &str) -> bool {
    let bytes = code.as_bytes();
    let q_len = qualifier.len();
    let m_len = method.len();
    let mut start = 0;
    while let Some(pos) = code[start..].find(qualifier) {
        let abs = start + pos;
        let end = abs + q_len;
        let before_ok = abs == 0 || !is_ident_byte(bytes[abs - 1]);
        let after_ok = end == bytes.len() || !is_ident_byte(bytes[end]);
        if before_ok && after_ok {
            let rest = code[end..].trim_start();
            if let Some(after_colons) = rest.strip_prefix("::") {
                let after_colons = after_colons.trim_start();
                if let Some(after_method) = after_colons.strip_prefix(method) {
                    let boundary_ok =
                        after_method.is_empty() || !is_ident_byte(after_method.as_bytes()[0]);
                    if boundary_ok && m_len > 0 {
                        return true;
                    }
                }
            }
        }
        start = abs + 1;
    }
    false
}

/// Replaces Rust comments, string literals, raw strings, and char literals with
/// whitespace while preserving newlines so downstream structural scanning is exact.
fn strip_comments_and_strings(source: &str) -> String {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut out = Vec::with_capacity(len);
    let mut i = 0;

    while i < len {
        // Line comment: // ...
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            while i < len && bytes[i] != b'\n' {
                out.push(b' ');
                i += 1;
            }
            continue;
        }

        // Nested block comment: /* ... */
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            out.extend_from_slice(b"  ");
            i += 2;
            let mut depth = 1usize;
            while i < len && depth > 0 {
                if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    depth += 1;
                    out.extend_from_slice(b"  ");
                    i += 2;
                } else if i + 1 < len && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    depth -= 1;
                    out.extend_from_slice(b"  ");
                    i += 2;
                } else {
                    out.push(if bytes[i] == b'\n' { b'\n' } else { b' ' });
                    i += 1;
                }
            }
            continue;
        }

        // Raw string literal: r"...", r#"..."#, br"...", br#"..."#
        let prev_is_ident = i > 0 && is_ident_byte(bytes[i - 1]);
        if !prev_is_ident {
            let raw_start = if bytes[i] == b'r' {
                Some(i + 1)
            } else if i + 1 < len && bytes[i] == b'b' && bytes[i + 1] == b'r' {
                Some(i + 2)
            } else {
                None
            };

            if let Some(mut j) = raw_start {
                let mut hashes = 0usize;
                while j < len && bytes[j] == b'#' {
                    hashes += 1;
                    j += 1;
                }
                if j < len && bytes[j] == b'"' {
                    // Consume prefix and opening quote
                    while i <= j {
                        out.push(b' ');
                        i += 1;
                    }
                    // Scan until closing `"` followed by `hashes` `#`s
                    while i < len {
                        if bytes[i] == b'"' {
                            let mut matched = 0usize;
                            while matched < hashes
                                && i + 1 + matched < len
                                && bytes[i + 1 + matched] == b'#'
                            {
                                matched += 1;
                            }
                            if matched == hashes {
                                out.extend(std::iter::repeat_n(b' ', hashes + 1));
                                i += hashes + 1;
                                break;
                            }
                        }
                        out.push(if bytes[i] == b'\n' { b'\n' } else { b' ' });
                        i += 1;
                    }
                    continue;
                }
            }
        }

        // Normal string literal: "..."
        if bytes[i] == b'"' {
            out.push(b' ');
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    out.push(b' ');
                    out.push(if bytes[i + 1] == b'\n' { b'\n' } else { b' ' });
                    i += 2;
                } else if bytes[i] == b'"' {
                    out.push(b' ');
                    i += 1;
                    break;
                } else {
                    out.push(if bytes[i] == b'\n' { b'\n' } else { b' ' });
                    i += 1;
                }
            }
            continue;
        }

        // Char literal (distinguished from lifetime `'a`)
        if bytes[i] == b'\'' {
            if i + 3 < len && bytes[i + 1] == b'\\' {
                // Escaped char literal like `'\''`, `'\n'`, `'\x7f'`, `'\u{...}'`
                if let Some(rel_close) = bytes[i + 3..]
                    .iter()
                    .position(|&b| b == b'\'' || b == b'\n')
                {
                    let close_idx = i + 3 + rel_close;
                    if bytes[close_idx] == b'\'' {
                        while i <= close_idx {
                            out.push(b' ');
                            i += 1;
                        }
                        continue;
                    }
                }
            } else if i + 1 < len
                && bytes[i + 1] != b'\''
                && let Some(ch) = source[i + 1..].chars().next()
            {
                let close_idx = i + 1 + ch.len_utf8();
                if close_idx < len && bytes[close_idx] == b'\'' {
                    while i <= close_idx {
                        out.push(b' ');
                        i += 1;
                    }
                    continue;
                }
            }
        }

        out.push(bytes[i]);
        i += 1;
    }

    String::from_utf8(out).expect("stripped ASCII/UTF-8 remains valid UTF-8")
}

/// Removes items annotated with `#[cfg(test)]` (both block items like `mod tests { ... }`
/// and semicolon-terminated items like `use ...;`) from comment/string-stripped code.
fn strip_cfg_test_items(code: &str) -> String {
    let bytes = code.as_bytes();
    let len = bytes.len();
    let mut out = Vec::with_capacity(len);
    let mut i = 0;

    while i < len {
        if bytes[i] == b'#'
            && let Some((attr_end, true)) = parse_outer_attribute(bytes, i)
        {
            // Blank out the `#[cfg(test)]` attribute itself
            blank_range(&mut out, &bytes[i..attr_end]);
            i = attr_end;

            // Skip any additional outer attributes stacked on the same item
            loop {
                let ws_start = i;
                while i < len && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                blank_range(&mut out, &bytes[ws_start..i]);
                if i < len
                    && bytes[i] == b'#'
                    && let Some((next_end, _)) = parse_outer_attribute(bytes, i)
                {
                    blank_range(&mut out, &bytes[i..next_end]);
                    i = next_end;
                    continue;
                }
                break;
            }

            // Skip the annotated item until matching `}` or top-level `;`
            let mut brace_depth = 0usize;
            let mut paren_depth = 0usize;
            let mut bracket_depth = 0usize;
            while i < len {
                let b = bytes[i];
                out.push(if b == b'\n' { b'\n' } else { b' ' });
                i += 1;
                match b {
                    b'{' => brace_depth += 1,
                    b'}' => {
                        brace_depth = brace_depth.saturating_sub(1);
                        if brace_depth == 0 && paren_depth == 0 && bracket_depth == 0 {
                            break;
                        }
                    }
                    b'(' => paren_depth += 1,
                    b')' => paren_depth = paren_depth.saturating_sub(1),
                    b'[' => bracket_depth += 1,
                    b']' => bracket_depth = bracket_depth.saturating_sub(1),
                    b';' if brace_depth == 0 && paren_depth == 0 && bracket_depth == 0 => break,
                    _ => {}
                }
            }
            continue;
        }

        out.push(bytes[i]);
        i += 1;
    }

    String::from_utf8(out).expect("cfg(test)-stripped code remains valid UTF-8")
}

fn parse_outer_attribute(bytes: &[u8], start: usize) -> Option<(usize, bool)> {
    let len = bytes.len();
    if start >= len || bytes[start] != b'#' {
        return None;
    }
    let mut j = start + 1;
    while j < len && bytes[j].is_ascii_whitespace() {
        j += 1;
    }
    if j >= len || bytes[j] != b'[' {
        return None;
    }
    let inner_start = j + 1;
    let mut depth = 1usize;
    j += 1;
    while j < len && depth > 0 {
        match bytes[j] {
            b'[' => depth += 1,
            b']' => depth -= 1,
            _ => {}
        }
        j += 1;
    }
    if depth != 0 {
        return None;
    }
    let inner_end = j - 1;
    let compact: String = bytes[inner_start..inner_end]
        .iter()
        .filter(|b| !b.is_ascii_whitespace())
        .map(|&b| b as char)
        .collect();
    Some((j, compact == "cfg(test)"))
}

fn blank_range(out: &mut Vec<u8>, slice: &[u8]) {
    for &b in slice {
        out.push(if b == b'\n' { b'\n' } else { b' ' });
    }
}

#[test]
fn production_src_obeys_write_boundary() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let src_dir = manifest_dir.join("src");
    assert!(src_dir.is_dir(), "expected src/ directory at {src_dir:?}");

    let mut violations = Vec::new();
    let mut files_audited = 0usize;

    for entry in WalkDir::new(&src_dir).sort_by_file_name() {
        let entry = entry.expect("walk src/");
        if !entry.file_type().is_file() {
            continue;
        }
        if entry.path().extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let rel_path = entry
            .path()
            .strip_prefix(manifest_dir)
            .expect("strip manifest prefix")
            .to_string_lossy()
            .replace('\\', "/");
        let source = fs::read_to_string(entry.path()).expect("read source file");
        violations.extend(audit_source(&rel_path, &source));
        files_audited += 1;
    }

    assert!(
        files_audited > 0,
        "expected at least one .rs file under src/"
    );
    assert!(
        violations.is_empty(),
        "write-boundary audit found {} violation(s):\n{}",
        violations.len(),
        violations
            .iter()
            .map(|v| format!("  - [{}] {}: {}", v.rule, v.rel_path, v.detail))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn auditor_catches_forbidden_fs_mutations_outside_allowed_writers() {
    let cases = [
        ("File::create(\"x\")", "File::create"),
        ("std::fs::File::create_new(\"x\")", "File::create_new"),
        ("fs::write(\"x\", b\"hi\")", "fs::write"),
        ("std::fs::copy(\"a\", \"b\")", "fs::copy"),
        ("fs::rename(\"a\", \"b\")", "fs::rename"),
        ("fs::remove_file(\"a\")", "fs::remove_file"),
        ("fs::remove_dir(\"a\")", "fs::remove_dir"),
        ("fs::remove_dir_all(\"a\")", "fs::remove_dir_all"),
        ("fs::create_dir(\"a\")", "fs::create_dir"),
        ("fs::create_dir_all(\"a\")", "fs::create_dir_all"),
        (
            "let _ = std::fs::OpenOptions::new().write(true).open(\"a\");",
            "OpenOptions.write",
        ),
        (
            "let mut o = OpenOptions::new(); o.create(true);",
            "OpenOptions.create",
        ),
        (
            "let mut o = OpenOptions::new(); o.append(true);",
            "OpenOptions.append",
        ),
        (
            "let _ = std::fs::File::options().write(true).open(\"a\");",
            "File::options",
        ),
        (
            "use std::fs::{self, write}; let _ = write(\"a\", b\"b\");",
            "grouped fs::{write} import",
        ),
        (
            "use std::fs::*; let _ = remove_file(\"a\");",
            "glob fs::* import",
        ),
        (
            "let _ = std::fs::DirBuilder::new().create(\"a\");",
            "DirBuilder",
        ),
        ("let _ = std::fs::soft_link(\"a\", \"b\");", "fs::soft_link"),
        (
            "let _ = std::os::unix::fs::symlink(\"a\", \"b\");",
            "symlink",
        ),
    ];

    let mut failures = Vec::new();
    for (snippet, label) in cases {
        let src = format!("pub fn bad() {{ {snippet}; }}");
        let violations = audit_source("src/stages/analyze.rs", &src);
        if violations.is_empty() {
            failures.push(format!("expected violation for {label}: {snippet}"));
        }
    }
    assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
}

#[test]
fn auditor_allows_fs_mutations_in_designated_writer_files() {
    let src = r#"
use std::fs::{self, File, OpenOptions};
pub fn write_it() {
    let _ = fs::create_dir_all("a");
    let _ = File::create("a/b");
    let _ = fs::rename("a/b", "a/c");
    let _ = OpenOptions::new().create(true).append(true).open("log");
}
"#;
    let mut failures = Vec::new();
    for allowed in ALLOWED_FS_WRITER_PATHS {
        let violations = audit_source(allowed, src);
        if !violations.is_empty() {
            failures.push(format!(
                "expected no violations in {allowed}, got {violations:?}"
            ));
        }
    }
    assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
}

#[test]
fn auditor_catches_lofty_tag_mutations_anywhere_including_writers() {
    let snippets = [
        "tag.save_to(&mut file, WriteOptions::default())",
        "tag.save_to_path(path, WriteOptions::default())",
        "tagged_file.write_to(&mut file, WriteOptions::default())",
        "TagType::Id3v2.remove_from(&mut file)",
        "TagType::Id3v2.remove_from_path(path)",
    ];
    let paths = [
        "src/io/audio_probe.rs",
        "src/stages/execute/writer.rs",
        "src/io/artifact_writer.rs",
    ];

    let mut failures = Vec::new();
    for path in paths {
        for snippet in snippets {
            let src = format!("pub fn mutate() {{ let _ = {snippet}; }}");
            let violations = audit_source(path, &src);
            if violations.is_empty() {
                failures.push(format!("expected lofty violation in {path} for {snippet}"));
            }
        }
    }
    assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
}

#[test]
fn auditor_ignores_comments_strings_and_cfg_test_blocks_but_audits_code_after() {
    let safe_src = r#"
// Never call fs::write or File::create or save_to_path here!
/* Multi-line comment:
   fs::rename("a", "b");
   /* nested comment: tag.write_to(&mut f) */
*/
pub fn safe<'a>() -> (&'a str, char, char, char) {
    ("fs::write File::create save_to_path", '\'', '{', 'é')
}

#[cfg(test)]
fn helper_with_array_sig(buf: [u8; 16]) {
    let _ = std::fs::write("tmp", buf);
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    #[test]
    fn fixture_creation_is_allowed_in_tests() {
        let _ = File::create("tmp");
        let _ = fs::write("tmp", b"ok");
        tag.save_to_path("tmp");
    }
}
"#;
    assert!(
        audit_source("src/io/audio_probe.rs", safe_src).is_empty(),
        "expected comments, strings, and #[cfg(test)] to be ignored"
    );

    let unsafe_after_test =
        format!("{safe_src}\npub fn sneaky() {{ let _ = fs::write(\"x\", b\"y\"); }}\n");
    let violations = audit_source("src/io/audio_probe.rs", &unsafe_after_test);
    assert!(
        !violations.is_empty(),
        "expected production code after #[cfg(test)] block to still be audited"
    );
}
