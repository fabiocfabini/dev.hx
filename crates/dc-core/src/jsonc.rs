//! JSON with comments (devcontainer.json): strip `//` and `/* */` comments and
//! trailing commas, then parse with serde_json.

pub fn parse(text: &str) -> Result<serde_json::Value, String> {
    serde_json::from_str(&strip(text)).map_err(|e| e.to_string())
}

/// Comments become spaces (keeps line/column numbers in errors); a comma
/// followed only by whitespace/comments and then `}` or `]` is dropped.
pub fn strip(text: &str) -> String {
    let b: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut in_str = false;
    while i < b.len() {
        let c = b[i];
        if in_str {
            out.push(c);
            if c == '\\' && i + 1 < b.len() {
                out.push(b[i + 1]);
                i += 2;
                continue;
            }
            if c == '"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        match c {
            '"' => {
                in_str = true;
                out.push(c);
                i += 1;
            }
            '/' if b.get(i + 1) == Some(&'/') => {
                while i < b.len() && b[i] != '\n' {
                    out.push(' ');
                    i += 1;
                }
            }
            '/' if b.get(i + 1) == Some(&'*') => {
                out.push_str("  ");
                i += 2;
                while i < b.len() && !(b[i] == '*' && b.get(i + 1) == Some(&'/')) {
                    out.push(if b[i] == '\n' { '\n' } else { ' ' });
                    i += 1;
                }
                out.push_str("  ");
                i += 2;
            }
            ',' => {
                // Look ahead past whitespace (comments were not yet stripped
                // there, so check the stripped remainder lazily).
                let rest = strip(&b[i + 1..].iter().collect::<String>());
                let next = rest.chars().find(|c| !c.is_whitespace());
                if matches!(next, Some('}') | Some(']')) {
                    out.push(' ');
                } else {
                    out.push(',');
                }
                out.push_str(&rest);
                return out;
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_and_trailing_commas() {
        let v = parse(
            r#"{
  // line comment
  "image": "x", /* block
  comment */ "a": [1, 2,],
  "url": "http://not-a-comment", "s": "a,}",
}"#,
        )
        .unwrap();
        assert_eq!(v["image"], "x");
        assert_eq!(v["a"], serde_json::json!([1, 2]));
        assert_eq!(v["url"], "http://not-a-comment");
        assert_eq!(v["s"], "a,}");
    }

    #[test]
    fn errors_are_reported() {
        assert!(parse("{ \"a\": }").is_err());
    }
}
