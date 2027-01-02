//! The lines of an INI file as the engine counts them (`FParse::LineExtended`,
//! which `FConfigFile` reads with). That isn't always what an editor shows: a
//! `|` outside quotes begins a new line, a `\` at the end of one or an open `{`
//! goes on in the next, and `//` begins a remark.

/// Each line of `text` without its remark and the blanks behind it. Empty ones
/// are left out.
pub(super) fn lines(text: &str) -> Vec<String> {
    let signs: Vec<char> = text.chars().collect();
    let is_end = |at: usize| matches!(signs.get(at), Some('\r' | '\n'));
    let mut found = Vec::new();
    let mut at = 0;
    while at < signs.len() {
        let mut line = String::new();
        let (mut quoted, mut remark, mut depth) = (false, false, 0_usize);
        while let Some(&sign) = signs.get(at).filter(|_| depth > 0 || !is_end(at)) {
            let next = signs.get(at + 1).copied();
            remark |= !quoted && sign == '/' && next == Some('/');
            match sign {
                '|' if !quoted => break,
                '\r' | '\n' => {
                    line.push(' ');
                    at += 1 + usize::from(is_end(at + 1));
                }
                '\\' if !quoted && is_end(at + 1) => {
                    line.push(' ');
                    at += 2 + usize::from(is_end(at + 2));
                }
                '{' if !quoted => {
                    depth += 1;
                    at += 1;
                }
                '}' if !quoted && depth > 0 => {
                    depth -= 1;
                    at += 1;
                }
                '\\' if quoted && !remark && matches!(next, Some('"' | '\\')) => {
                    line.push(sign);
                    line.extend(next);
                    at += 2;
                }
                _ => {
                    quoted ^= sign == '"';
                    if !remark {
                        line.push(sign);
                    }
                    at += 1;
                }
            }
        }
        while is_end(at) || signs.get(at) == Some(&'|') {
            at += 1;
        }
        line.truncate(line.trim_end().len());
        if !line.is_empty() {
            found.push(line);
        }
    }
    found
}

/// The name of the section that begins with this line, if one does.
pub(super) fn section(line: &str) -> Option<&str> {
    line.strip_prefix('[')?.strip_suffix(']')
}

/// The key and the value in this line, if it has any.
pub(super) fn entry(line: &str) -> Option<(&str, &str)> {
    let (key, value) = line.split_once('=').filter(|_| !line.starts_with(';'))?;
    Some((key.trim(), value.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_what_the_engine_takes_for_one() {
        for (text, expected) in [
            ("", &[] as &[&str]),
            ("[A]\r\nB=1 \r\n\r\n;c\nD=2", &["[A]", "B=1", ";c", "D=2"]),
            // Several in one.
            ("[A]|B=1||C=2\nD=3", &["[A]", "B=1", "C=2", "D=3"]),
            ("B=\"1|2\"|C=3", &["B=\"1|2\"", "C=3"]),
            ("|[A]\n", &["[A]"]),
            // One over several.
            ("B=1\\\r\n2\nC=3", &["B=1 2", "C=3"]),
            ("B=1\\\n", &["B=1"]),
            ("B={1,\r\n2}\nC=3", &["B=1, 2", "C=3"]),
            ("B={1\n[A]\nC=3", &["B=1 [A] C=3"]),
            ("B={{1}\n2}3\nC}=3", &["B=1 23", "C}=3"]),
            ("B=\"{\"\nC=\"\\\nD=3", &["B=\"{\"", "C=\"\\", "D=3"]),
            // Remarks, which don't end what was begun.
            ("B=1 // x\nC=2//{\nD=3\n}", &["B=1", "C=2 "]),
            ("B=\"C//D\" // x|E=1", &["B=\"C//D\"", "E=1"]),
            ("B=\"a\\\"//b\"//c\nD=1", &["B=\"a\\\"//b\"", "D=1"]),
            ("//[A]\n ", &[]),
        ] {
            let found = lines(text);
            let found: Vec<_> = found.iter().map(|line| line.trim_end()).collect();
            let expected: Vec<_> = expected.iter().map(|line| line.trim_end()).collect();
            assert_eq!(found, expected, "{text:?}");
        }
    }

    #[test]
    fn sections_and_entries() {
        assert_eq!(section("[A.B]"), Some("A.B"));
        for line in [" [A]", "[A] x", "[", "A"] {
            assert_eq!(section(line), None, "{line:?}");
        }
        assert_eq!(entry(" a = b=c "), Some(("a", "b=c")));
        assert_eq!((entry(";a=b"), entry("a")), (None, None));
    }
}
