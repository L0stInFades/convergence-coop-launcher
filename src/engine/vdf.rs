//! Reader for Valve's KeyValues text format (`.vdf`, `.acf`).

use std::{iter::Peekable, str::Chars};

#[derive(Debug)]
pub enum Node {
    Text(String),
    Map(Vec<(String, Node)>),
}

impl Node {
    /// Steam is not consistent about key casing, so neither is this lookup.
    pub fn get(&self, key: &str) -> Option<&Node> {
        self.entries().iter().find(|(name, _)| name.eq_ignore_ascii_case(key)).map(|(_, node)| node)
    }

    pub fn entries(&self) -> &[(String, Node)] {
        match self {
            Node::Map(entries) => entries,
            Node::Text(_) => &[],
        }
    }

    pub fn text(&self) -> Option<&str> {
        match self {
            Node::Text(text) => Some(text),
            Node::Map(_) => None,
        }
    }
}

enum Token {
    Text(String),
    Open,
    Close,
}

/// Returns `None` for truncated or malformed input, such as a file Steam is
/// rewriting at this very moment.
pub fn parse(source: &str) -> Option<Node> {
    let mut chars = source.trim_start_matches('\u{feff}').chars().peekable();
    let root = map(&mut chars, true)?;
    Some(Node::Map(root))
}

fn map(chars: &mut Peekable<Chars>, root: bool) -> Option<Vec<(String, Node)>> {
    let mut entries = Vec::new();
    loop {
        let key = match token(chars) {
            Some(Token::Text(key)) => key,
            Some(Token::Close) if !root => return Some(entries),
            None if root => return Some(entries),
            _ => return None,
        };
        let value = match token(chars)? {
            Token::Text(text) => Node::Text(text),
            Token::Open => Node::Map(map(chars, false)?),
            Token::Close => return None,
        };
        entries.push((key, value));
    }
}

fn token(chars: &mut Peekable<Chars>) -> Option<Token> {
    loop {
        match chars.next()? {
            '{' => return Some(Token::Open),
            '}' => return Some(Token::Close),
            '"' => return quoted(chars).map(Token::Text),
            '/' if chars.peek() == Some(&'/') => while chars.next()? != '\n' {},
            c if c.is_whitespace() => {}
            c => {
                let mut word = String::from(c);
                while let Some(c) = chars.next_if(|c| !c.is_whitespace() && !"{}\"".contains(*c)) {
                    word.push(c);
                }
                return Some(Token::Text(word));
            }
        }
    }
}

fn quoted(chars: &mut Peekable<Chars>) -> Option<String> {
    let mut text = String::new();
    loop {
        match chars.next()? {
            '"' => return Some(text),
            '\\' => text.push(match chars.next()? {
                'n' => '\n',
                't' => '\t',
                c => c,
            }),
            c => text.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_nested_maps_and_escaped_paths() {
        let root = parse(
            "\"libraryfolders\"\n{\n\t\"0\"\n\t{\n\t\t\"path\"\t\t\"D:\\\\SteamLibrary\"\n\t\t\"apps\" { }\n\t}\n}\n",
        )
        .unwrap();
        let library = root.get("LibraryFolders").unwrap().get("0").unwrap();
        assert_eq!(library.get("path").unwrap().text(), Some(r"D:\SteamLibrary"));
        assert!(library.get("apps").unwrap().entries().is_empty());
    }

    #[test]
    fn rejects_a_half_written_file() {
        assert!(parse("\"AppState\"\n{\n\t\"StateFlags\"\t\"4").is_none());
        assert!(parse("\"AppState\"\n{\n\t\"StateFlags\"\t\"4\"\n").is_none());
    }
}
