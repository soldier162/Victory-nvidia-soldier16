//! What the translator fingerprint (`build.rs`) reads of a file. Shared by the build
//! script and, for its tests, `src/shader_cache.rs`, so both see one definition.

use std::collections::{BTreeMap, BTreeSet};

/// Rust source without its comments, trailing spaces and blank lines.
/// Strings, raw strings, raw identifiers, char and byte literals and lifetimes are kept
/// as they are.
pub(crate) fn code(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'/' && b.get(i + 1) == Some(&b'/') {
            // A line comment runs to the end of the line (the newline is kept).
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
            // Block comments nest.
            let mut depth = 0;
            while i < b.len() {
                if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
                    depth += 1;
                    i += 2;
                } else if b[i] == b'*' && b.get(i + 1) == Some(&b'/') {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            out.push(b' ');
        } else if c == b'r' && matches!(b.get(i + 1), Some(b'"' | b'#')) && !ident(b, i) {
            // A raw string (`r"..."`, `r#"..."#`, also after a `b`), or a raw identifier
            // (`r#type`), which is no string and is kept as it is.
            let start = i;
            i += 1;
            let mut hashes = 0;
            while b.get(i) == Some(&b'#') {
                hashes += 1;
                i += 1;
            }
            if b.get(i) != Some(&b'"') {
                out.extend_from_slice(&b[start..i]);
                continue;
            }
            i += 1;
            while i < b.len() {
                if b[i] == b'"'
                    && b[i + 1..]
                        .iter()
                        .take(hashes)
                        .filter(|&&h| h == b'#')
                        .count()
                        == hashes
                {
                    i += 1 + hashes;
                    break;
                }
                i += 1;
            }
            out.extend_from_slice(&b[start..i.min(b.len())]);
        } else if c == b'"' {
            let start = i;
            i += 1;
            while i < b.len() && b[i] != b'"' {
                i += if b[i] == b'\\' { 2 } else { 1 };
            }
            i += 1;
            out.extend_from_slice(&b[start..i.min(b.len())]);
        } else if c == b'\'' {
            // A char literal ('x', '\n', '\u{..}'), or a lifetime ('a).
            let start = i;
            let end = if b.get(i + 1) == Some(&b'\\') {
                b.get(i + 3..)
                    .and_then(|r| r.iter().position(|&x| x == b'\''))
                    .map(|p| i + 4 + p)
            } else {
                let len = text[i + 1..].chars().next().map_or(1, char::len_utf8);
                (b.get(i + 1 + len) == Some(&b'\'')).then_some(i + 2 + len)
            };
            i = end.unwrap_or(i + 1);
            out.extend_from_slice(&b[start..i.min(b.len())]);
        } else {
            out.push(c);
            i += 1;
        }
    }
    let text = String::from_utf8_lossy(&out);
    let mut kept = String::with_capacity(text.len());
    for line in text.lines().map(str::trim_end).filter(|l| !l.is_empty()) {
        kept.push_str(line);
        kept.push('\n');
    }
    kept
}

/// Whether the `r` at `i` ends an identifier (`bar"`) rather than starting a raw string
/// (`r"`, `br"`).
fn ident(b: &[u8], i: usize) -> bool {
    let word = |j: usize| b[j].is_ascii_alphanumeric() || b[j] == b'_';
    match i {
        0 => false,
        1 => b[0] != b'b' && word(0),
        _ if b[i - 1] == b'b' => word(i - 2),
        _ => word(i - 1),
    }
}

/// The `Cargo.lock` entries of `root` and everything it depends on.
pub(crate) fn locked(lock: &str, root: &str) -> String {
    let mut packages: BTreeMap<String, String> = BTreeMap::new();
    let mut deps: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for block in lock.split("[[package]]").skip(1) {
        let block = block.split("\n[").next().unwrap_or(block).trim();
        let Some(name) = block.lines().find_map(|l| l.strip_prefix("name = ")) else {
            continue;
        };
        let name = name.trim_matches('"').to_string();
        let mut list = Vec::new();
        if let Some(rest) = block.split("dependencies = [").nth(1) {
            for dep in rest.split(']').next().unwrap_or("").split(',') {
                let dep = dep.trim().trim_matches('"');
                if let Some(dep) = dep.split(' ').next().filter(|d| !d.is_empty()) {
                    list.push(dep.to_string());
                }
            }
        }
        // A name locked twice (two versions) keeps both entries.
        packages.entry(name.clone()).or_default().push_str(block);
        deps.entry(name).or_default().extend(list);
    }
    let mut seen = BTreeSet::new();
    let mut todo = vec![root.to_string()];
    while let Some(name) = todo.pop() {
        if seen.insert(name.clone()) {
            todo.extend(deps.get(&name).into_iter().flatten().cloned());
        }
    }
    seen.iter()
        .filter_map(|n| packages.get(n))
        .map(|b| format!("{b}\n"))
        .collect()
}

/// `code` without its test modules (`#[cfg(test)] mod name { .. }`). A block whose end is
/// not found is kept: a wrong guess here would hide a translator change from the
/// fingerprint, so the doubtful case costs a translation, never a stale one.
pub(crate) fn untested(code: &str) -> String {
    let lines: Vec<&str> = code.lines().collect();
    let mut out = String::with_capacity(code.len());
    let mut i = 0;
    while i < lines.len() {
        let open = test_cfg(lines[i].trim())
            && lines
                .get(i + 1)
                .is_some_and(|l| l.trim_start().starts_with("mod ") && l.ends_with('{'));
        if open && let Some(end) = block_end(&lines[i + 1..]) {
            i += 2 + end;
            continue;
        }
        out.push_str(lines[i]);
        out.push('\n');
        i += 1;
    }
    out
}

/// The line of `lines` that closes the brace the first one opens, when it ends the line.
fn block_end(lines: &[&str]) -> Option<usize> {
    let mut depth = 0i32;
    for (n, line) in lines.iter().enumerate() {
        let b = line.as_bytes();
        let mut i = 0;
        while i < b.len() {
            match b[i] {
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return (i + 1 == b.len()).then_some(n);
                    }
                }
                // Strings and char literals may hold braces. One that runs over lines
                // or is raw is not followed: give up.
                b'"' => {
                    if i > 0 && matches!(b[i - 1], b'r' | b'#') {
                        return None;
                    }
                    i += 1;
                    while i < b.len() && b[i] != b'"' {
                        i += if b[i] == b'\\' { 2 } else { 1 };
                    }
                    if i >= b.len() {
                        return None;
                    }
                }
                b'\'' if b.get(i + 2) == Some(&b'\'') => i += 2,
                b'\'' if b.get(i + 1) == Some(&b'\\') => {
                    i += 2 + b.get(i + 3..)?.iter().position(|&x| x == b'\'')? + 1;
                }
                _ => {}
            }
            i += 1;
        }
    }
    None
}

/// Whether a `#[cfg(..)]` line keeps what follows out of every build but tests: `test`
/// as a whole word (not `latest` or `testing`), as `test` or `all(test, windows)`; not
/// `any(test, ..)` or `not(test)`.
fn test_cfg(line: &str) -> bool {
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let b = line.as_bytes();
    let has_test = line
        .match_indices("test")
        .any(|(at, _)| (at == 0 || !word(b[at - 1])) && b.get(at + 4).is_none_or(|&c| !word(c)));
    line.starts_with("#[cfg(") && has_test && !line.contains("any(") && !line.contains("not(")
}

/// Whether the `mod` line of the file at `path` (in its folder's `mod.rs` or `lib.rs`) is
/// behind a `cfg` that needs `test`.
pub(crate) fn tests_only(path: &std::path::Path) -> bool {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let dir = path.parent().unwrap_or(std::path::Path::new("."));
    ["mod.rs", "lib.rs"].iter().any(|parent| {
        let text = std::fs::read_to_string(dir.join(parent)).unwrap_or_default();
        let lines: Vec<&str> = text.lines().map(str::trim).collect();
        lines
            .windows(2)
            .any(|w| w[1] == format!("mod {stem};") && test_cfg(w[0]))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_drops_comments_and_blank_lines() {
        let text = "// head\nfn a() { // tail   \n\n    let x = 1; /* mid /* nested */ still */ let y = 2;\n}\n   \n";
        assert_eq!(code(text), "fn a() {\n    let x = 1;   let y = 2;\n}\n");
    }

    #[test]
    fn code_keeps_literals_whole() {
        for text in [
            "let s = \"// not a comment\";\n",
            "let s = \"a \\\" /* b \\\\\";\n",
            "let s = r\"// raw\";\n",
            "let s = r#\"say \"hi\" // there\"#;\n",
            "let s = br##\"x \"# y // z\"##;\n",
            "let s = b\"// bytes\";\n",
            "let r#type = 1; let c = '/'; let d = '\\''; let e = '\"'; let f = '\\u{1F600}';\n",
            "let c = b'/'; let d = b'\"'; let u = '\u{e9}';\n",
            "fn f<'a>(x: &'a str) -> &'static str { x }\n",
        ] {
            assert_eq!(code(text), text, "{text}");
        }
        // What follows a literal is read as code again.
        assert_eq!(
            code("let s = \"//\"; // gone\nlet t = 1;\n"),
            "let s = \"//\";\nlet t = 1;\n"
        );
        assert_eq!(
            code("let c = '\"'; // \"\nlet t = 1;\n"),
            "let c = '\"';\nlet t = 1;\n"
        );
        assert_eq!(code("fn f<'a>() {} // 'x\n"), "fn f<'a>() {}\n");
        // An identifier ending in `r` is no raw string.
        assert_eq!(code("let bar = foo\"x\"; // c\n"), "let bar = foo\"x\";\n");
    }

    #[test]
    fn code_is_idempotent() {
        let text = "// c\nfn a<'a>() { let s = r#\"/* x \"# ; /* y */ }\n\n";
        let once = code(text);
        assert_eq!(code(&once), once);
    }

    #[test]
    fn code_survives_unterminated_input() {
        for text in [
            "\"open",
            "r#\"open",
            "/* open",
            "'",
            "'\\",
            "let c = '",
            "r#",
        ] {
            let _ = code(text);
        }
    }

    const LOCK: &str = r#"version = 4

[[package]]
name = "app"
version = "0.1.0"
dependencies = [
 "lib",
 "other",
]

[[package]]
name = "lib"
version = "0.1.0"
dependencies = [
 "leaf 0.2.0",
]

[[package]]
name = "leaf"
version = "0.2.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "aa"

[[package]]
name = "leaf"
version = "0.3.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "bb"

[[package]]
name = "other"
version = "0.1.0"
"#;

    #[test]
    fn locked_keeps_what_a_package_is_built_from() {
        let lib = locked(LOCK, "lib");
        assert!(lib.contains("name = \"lib\""));
        // A name locked twice keeps both versions.
        assert!(lib.contains("checksum = \"aa\"") && lib.contains("checksum = \"bb\""));
        assert!(!lib.contains("name = \"app\"") && !lib.contains("name = \"other\""));
        // A change to a package it is not built from changes nothing.
        let edited = LOCK.replace(
            "name = \"other\"\nversion = \"0.1.0\"",
            "name = \"other\"\nversion = \"9.9.9\"",
        );
        assert_ne!(edited, LOCK);
        assert_eq!(locked(&edited, "lib"), lib);
        assert_ne!(locked(&edited, "app"), locked(LOCK, "app"));
        // A package that is not locked has nothing.
        assert_eq!(locked(LOCK, "missing"), "");
    }

    #[test]
    fn locked_reads_the_real_lock() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let lock = std::fs::read_to_string(root.join("Cargo.lock"))
            .unwrap()
            .replace('\r', "");
        let shader = locked(&lock, "victory-shader");
        assert!(shader.contains("name = \"victory-shader\""));
        assert!(!shader.contains("name = \"victory-gpu\""));
        assert!(shader.len() < lock.len());
    }

    /// Every source of the translator: a comment and a blank line change nothing, a digit
    /// does, and the code that is left is as balanced as the file was.
    #[test]
    fn real_translator_sources_fingerprint_by_code() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../victory-shader/src");
        let mut dirs = vec![src];
        let mut seen = 0;
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    dirs.push(path);
                    continue;
                }
                if path.extension().is_none_or(|e| e != "rs") {
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap().replace('\r', "");
                let plain = code(&text);
                let what = path.display();
                assert_eq!(code(&plain), plain, "{what}: not idempotent");
                let touched = format!("// a {{ ( [ comment\n\n{text}\n  \n/* {{ */\n");
                assert_eq!(code(&touched), plain, "{what}: a comment changed it");
                if let Some(at) = plain.find(|c: char| c.is_ascii_digit()) {
                    let mut changed = plain.clone().into_bytes();
                    changed[at] = if changed[at] == b'7' { b'3' } else { b'7' };
                    assert_ne!(code(&String::from_utf8(changed).unwrap()), plain, "{what}");
                }
                // Only comments went: the bracket balance of the code stays where the
                // file's own was, apart from brackets that comments held.
                let balance = |t: &str, open: char, close: char| {
                    t.matches(open).count() as i64 - t.matches(close).count() as i64
                };
                let no_comment_lines: String = text
                    .lines()
                    .filter(|l| !l.trim_start().starts_with("//"))
                    .map(|l| format!("{l}\n"))
                    .collect();
                for (open, close) in [('{', '}'), ('(', ')'), ('[', ']')] {
                    let (a, b) = (
                        balance(&plain, open, close),
                        balance(&no_comment_lines, open, close),
                    );
                    assert!(
                        (a - b).abs() <= 8,
                        "{what}: {open}{close} balance {a} vs {b}"
                    );
                }
                seen += 1;
            }
        }
        assert!(seen > 50, "found only {seen} sources");
    }

    #[test]
    fn untested_drops_test_modules_only() {
        let kept = "fn a() {}\n#[cfg(not(test))]\nmod real {\n    fn b() {}\n}\n";
        assert_eq!(untested(kept), kept);
        for cfg in [
            "#[cfg(any(test, windows))]",
            "#[cfg(feature = \"latest\")]",
            "#[cfg(testing)]",
            "#[cfg(not(test))]",
        ] {
            let text = format!("{cfg}\nmod m {{\n    fn f() {{}}\n}}\n");
            assert_eq!(untested(&text), text, "{cfg}");
        }
        for cfg in ["#[cfg(test)]", "#[cfg(all(test, windows))]"] {
            let text = format!(
                "fn a() {{}}\n{cfg}\nmod tests {{\n    use super::*;\n    fn f() {{ if x {{ y() }} }}\n}}\nfn z() {{}}\n"
            );
            assert_eq!(untested(&text), "fn a() {}\nfn z() {}\n", "{cfg}");
        }
        // A test function (no module) stays: only whole modules go.
        let func = "#[cfg(test)]\nfn helper() {\n}\n";
        assert_eq!(untested(func), func);
    }

    #[test]
    fn untested_follows_braces_in_literals_and_keeps_what_it_cannot() {
        let text = "#[cfg(test)]\nmod tests {\n    const A: &str = \"}\";\n    const B: char = '}';\n    const C: char = '\\'';\n    fn f<'a>(_: &'a str) {}\n}\nfn after() {}\n";
        assert_eq!(untested(text), "fn after() {}\n");
        // A raw string, a string over several lines, a module never closed, and one
        // closed with code after the brace are kept whole.
        for body in [
            "    const A: &str = r\"}\";\n}\n",
            "    const A: &str = \"open\n}\n",
            "    fn f() {\n",
            "    fn f() {}\n} fn g() {}\n",
        ] {
            let text = format!("#[cfg(test)]\nmod tests {{\n{body}");
            assert_eq!(untested(&text), text, "{body}");
        }
    }

    #[test]
    fn test_cfg_takes_test_as_a_word() {
        for yes in [
            "#[cfg(test)]",
            "#[cfg(all(test, windows))]",
            "#[cfg(all(windows, test))]",
        ] {
            assert!(test_cfg(yes), "{yes}");
        }
        for no in [
            "#[cfg(latest)]",
            "#[cfg(testing)]",
            "#[cfg(feature = \"test_util\")]",
            "#[cfg(not(test))]",
            "#[cfg(any(test, windows))]",
            "#[derive(test)]",
        ] {
            assert!(!test_cfg(no), "{no}");
        }
    }

    #[test]
    fn tests_only_reads_the_parent_module_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("mod.rs"),
            "#[cfg(test)]\nmod a_tests;\nmod b_tests;\n#[cfg(not(test))]\nmod c_tests;\n  #[cfg(all(test, windows))]\n  mod d_tests;\n",
        )
        .unwrap();
        let at = |name: &str| tests_only(&dir.path().join(name));
        assert!(at("a_tests.rs") && at("d_tests.rs"));
        assert!(!at("b_tests.rs") && !at("c_tests.rs") && !at("e_tests.rs"));
    }

    /// A test module added to any real source leaves what is hashed as it was, and what is
    /// dropped is whole blocks: the bracket balance of the rest does not move.
    #[test]
    fn real_translator_sources_lose_only_their_test_modules() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../victory-shader/src");
        let mut dirs = vec![src];
        let (mut seen, mut with_tests) = (0, 0);
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    dirs.push(path);
                    continue;
                }
                if path.extension().is_none_or(|e| e != "rs") {
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap().replace('\r', "");
                let plain = code(&text);
                let rest = untested(&plain);
                let what = path.display();
                let added = format!(
                    "{plain}#[cfg(test)]\nmod added_tests {{\n    fn f() {{ let _ = ('{{', \"}}\"); }}\n}}\n"
                );
                assert_eq!(
                    untested(&added),
                    rest,
                    "{what}: an added test module is hashed"
                );
                for (open, close) in [('{', '}'), ('(', ')'), ('[', ']')] {
                    let balance =
                        |t: &str| t.matches(open).count() as i64 - t.matches(close).count() as i64;
                    // Braces in literals are not counted by either side alike only when a
                    // module holds them, so allow what such modules hold.
                    let held = balance(&plain) - balance(&rest);
                    assert!(held.abs() <= 16, "{what}: {open}{close} dropped {held}");
                }
                seen += 1;
                with_tests += usize::from(rest.len() < plain.len());
            }
        }
        assert!(
            seen > 50 && with_tests > 10,
            "{seen} sources, {with_tests} with test modules"
        );
    }
}
