//! lib/shell-words.ts: minimal POSIX-ish word splitting for agent command
//! lines. Whitespace separates words; single quotes are literal; double
//! quotes allow `\"` and `\\`; a backslash outside quotes escapes the next
//! character.

/// An unterminated quote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellWordsError(pub &'static str);

impl std::fmt::Display for ShellWordsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for ShellWordsError {}

pub fn split_shell_words(input: &str) -> Result<Vec<String>, ShellWordsError> {
    let chars: Vec<char> = input.chars().collect();
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '\'' {
            let end = chars[i + 1..]
                .iter()
                .position(|c| *c == '\'')
                .ok_or(ShellWordsError("unterminated single quote"))?;
            cur.extend(&chars[i + 1..i + 1 + end]);
            in_word = true;
            i += end + 2;
        } else if ch == '"' {
            i += 1;
            let mut closed = false;
            while i < chars.len() {
                let c = chars[i];
                if c == '"' {
                    closed = true;
                    i += 1;
                    break;
                }
                if c == '\\' && matches!(chars.get(i + 1), Some('"' | '\\')) {
                    cur.push(chars[i + 1]);
                    i += 2;
                    continue;
                }
                cur.push(c);
                i += 1;
            }
            if !closed {
                return Err(ShellWordsError("unterminated double quote"));
            }
            in_word = true;
        } else if ch == '\\' && i + 1 < chars.len() {
            cur.push(chars[i + 1]);
            in_word = true;
            i += 2;
        } else if ch.is_whitespace() {
            if in_word {
                words.push(std::mem::take(&mut cur));
            }
            cur.clear();
            in_word = false;
            i += 1;
        } else {
            cur.push(ch);
            in_word = true;
            i += 1;
        }
    }
    if in_word {
        words.push(cur);
    }
    Ok(words)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(s: &str) -> Vec<String> {
        split_shell_words(s).unwrap()
    }

    #[test]
    fn splits_on_whitespace_and_honours_quotes_and_escapes() {
        assert_eq!(
            split("aider --model sonnet"),
            ["aider", "--model", "sonnet"]
        );
        assert_eq!(
            split(r#"claude -p 'fix the bug' --x "a \"b\" c""#),
            ["claude", "-p", "fix the bug", "--x", "a \"b\" c"]
        );
        assert_eq!(split(r#"a\ b  """#), ["a b", ""]);
        assert!(split("   ").is_empty());
    }

    #[test]
    fn rejects_unterminated_quotes() {
        assert!(split_shell_words("a 'b").is_err());
        assert!(split_shell_words("a \"b").is_err());
    }
}
