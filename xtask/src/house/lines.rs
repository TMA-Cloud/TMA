//! What counts as code in a Rust file: not blank, not only a comment, and not
//! an item under `#[cfg(test)]`, wherever it is.

/// One line of code with its 1-based line number, whitespace collapsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub number: usize,
    pub text: String,
}

/// The file's code lines, without comments, blanks and items under `#[cfg(test)]`.
pub fn code_lines(source: &str) -> Vec<Line> {
    let mut out = Vec::new();
    let mut in_block = false;
    // The indentation of the test item being skipped. As rustfmt lays code out, its last
    // line is the first one that deep again to end in one of these.
    let mut test_item = None;
    for (index, raw) in source.lines().enumerate() {
        let indent = raw.len() - raw.trim_start().len();
        if !in_block && test_item.is_none() && raw.trim() == "#[cfg(test)]" {
            test_item = Some(indent);
            continue;
        }
        let text = strip_comments(raw, &mut in_block);
        if let Some(depth) = test_item {
            if indent == depth && text.trim_end().ends_with([';', '}', ',']) {
                test_item = None;
            }
            continue;
        }
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if !text.is_empty() {
            out.push(Line { number: index + 1, text });
        }
    }
    out
}

/// The line with `//` and `/* */` comments removed, outside string literals.
fn strip_comments(line: &str, in_block: &mut bool) -> String {
    let mut out = String::new();
    let mut chars = line.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if *in_block {
            if c == '*' && chars.peek() == Some(&'/') {
                chars.next();
                *in_block = false;
            }
            continue;
        }
        if in_string {
            out.push(c);
            if c == '\\' {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        match (c, chars.peek()) {
            ('/', Some('/')) => break,
            ('/', Some('*')) => {
                chars.next();
                *in_block = true;
            }
            ('"', _) => {
                in_string = true;
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

/// The whole file with comments removed, test module included (for name lookups).
pub fn without_comments(source: &str) -> String {
    let mut in_block = false;
    source
        .lines()
        .map(|line| {
            strip_comments(line, &mut in_block)
                + "
"
        })
        .collect()
}

/// Lines the size limit counts.
pub fn real_lines(source: &str) -> usize {
    code_lines(source).len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_code_but_not_comments_blanks_or_tests() {
        let source = "//! Module docs\n\nfn a() {\n    // why\n    let x = \"// not a comment\"; // trailing\n    /* block\n    still */ x\n}\n\n#[cfg(test)]\nmod tests {\n    fn t() {}\n}\n";
        let lines = code_lines(source);
        let texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, ["fn a() {", "let x = \"// not a comment\";", "x", "}"]);
        assert_eq!(lines[1].number, 5);
        assert_eq!(real_lines(source), 4);
    }

    #[test]
    fn only_the_item_under_cfg_test_is_skipped() {
        let source = "mod a;\n#[cfg(test)]\nmod tests; // why\n\nfn b() {\n    c();\n}\n\n#[cfg(test)]\n#[path = \"d.rs\"]\nmod d {\n    fn t(\n        x: u8,\n    ) {\n    }\n}\nfn e() {}\n";
        let texts: Vec<String> = code_lines(source).into_iter().map(|l| l.text).collect();
        assert_eq!(texts, ["mod a;", "fn b() {", "c();", "}", "fn e() {}"]);
    }
}
