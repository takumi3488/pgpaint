//! Lexical SQL helpers: statement splitting and tokenizing, without dependencies.

/// A non-empty SQL statement and its location in the original input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatementSpan<'a> {
    pub text: &'a str,
    /// Byte offset of the first non-whitespace byte in `text`.
    pub start_offset: usize,
    /// Zero-based position among non-empty statements.
    pub index: usize,
}

/// Splits a SQL batch at semicolons outside strings, quoted identifiers, and comments.
///
/// This is a lexical splitter, not a PostgreSQL parser. Unterminated lexical constructs
/// consume the remainder of the input so malformed SQL is never split inside a literal.
#[must_use]
pub fn split_statements(sql: &str) -> Vec<StatementSpan<'_>> {
    let mut spans = Vec::new();
    let mut statement_start = 0;
    let mut cursor = 0;
    let mut has_code = false;

    while let Some(piece) = next_piece(sql, cursor) {
        match piece.kind {
            PieceKind::Blank => {}
            PieceKind::Code => has_code = true,
            PieceKind::Separator => {
                push_span(sql, statement_start, cursor, has_code, &mut spans);
                statement_start = piece.end;
                has_code = false;
            }
        }
        cursor = piece.end;
    }

    push_span(sql, statement_start, sql.len(), has_code, &mut spans);
    spans
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PieceKind {
    /// Whitespace or a comment.
    Blank,
    Code,
    /// A semicolon between statements.
    Separator,
}

/// A character, or a whole comment, string or quoted identifier.
#[derive(Debug, Clone, Copy)]
struct Piece {
    kind: PieceKind,
    end: usize,
}

/// Reads the piece that starts at `cursor`; `None` at the end of the input.
fn next_piece(sql: &str, cursor: usize) -> Option<Piece> {
    let bytes = sql.as_bytes();
    let to_end = |end: Option<usize>| end.unwrap_or(bytes.len());
    let character = sql.get(cursor..)?.chars().next()?;
    let (kind, end) = if bytes[cursor..].starts_with(b"--") {
        (PieceKind::Blank, skip_line_comment(bytes, cursor + 2))
    } else if bytes[cursor..].starts_with(b"/*") {
        (PieceKind::Blank, to_end(skip_block_comment(bytes, cursor)))
    } else if character == '\'' {
        let escape = escape_string_starts_at(bytes, cursor);
        (
            PieceKind::Code,
            to_end(skip_quoted(sql, cursor, b'\'', escape)),
        )
    } else if character == '"' {
        (
            PieceKind::Code,
            to_end(skip_quoted(sql, cursor, b'"', false)),
        )
    } else if let Some(delimiter) = dollar_delimiter(sql, cursor) {
        (
            PieceKind::Code,
            to_end(skip_dollar_quoted(bytes, cursor, delimiter)),
        )
    } else if character == ';' {
        (PieceKind::Separator, cursor + 1)
    } else if character.is_whitespace() {
        (PieceKind::Blank, cursor + character.len_utf8())
    } else {
        (PieceKind::Code, cursor + character.len_utf8())
    };
    Some(Piece { kind, end })
}

fn push_span<'a>(
    sql: &'a str,
    start: usize,
    end: usize,
    has_code: bool,
    spans: &mut Vec<StatementSpan<'a>>,
) {
    if !has_code {
        return;
    }
    let raw = &sql[start..end];
    let leading_trimmed = raw.trim_start();
    let left_trim = raw.len() - leading_trimmed.len();
    let text = leading_trimmed.trim_end();
    if text.is_empty() {
        return;
    }
    spans.push(StatementSpan {
        text,
        start_offset: start + left_trim,
        index: spans.len(),
    });
}

fn skip_line_comment(bytes: &[u8], mut cursor: usize) -> usize {
    while cursor < bytes.len() && bytes[cursor] != b'\n' {
        cursor += 1;
    }
    cursor
}

fn skip_block_comment(bytes: &[u8], start: usize) -> Option<usize> {
    let mut cursor = start + 2;
    let mut depth = 1_usize;
    while cursor < bytes.len() {
        if bytes[cursor..].starts_with(b"/*") {
            depth += 1;
            cursor += 2;
        } else if bytes[cursor..].starts_with(b"*/") {
            depth -= 1;
            cursor += 2;
            if depth == 0 {
                return Some(cursor);
            }
        } else {
            cursor += 1;
        }
    }
    None
}

fn skip_quoted(sql: &str, quote_at: usize, quote: u8, escape: bool) -> Option<usize> {
    let bytes = sql.as_bytes();
    let mut cursor = quote_at + 1;
    while cursor < bytes.len() {
        if escape && bytes[cursor] == b'\\' {
            cursor += 1;
            cursor += sql.get(cursor..)?.chars().next()?.len_utf8();
        } else if bytes[cursor] == quote && bytes.get(cursor + 1) == Some(&quote) {
            cursor += 2;
        } else if bytes[cursor] == quote {
            return Some(cursor + 1);
        } else {
            cursor += sql.get(cursor..)?.chars().next()?.len_utf8();
        }
    }
    None
}

fn escape_string_starts_at(bytes: &[u8], quote_at: usize) -> bool {
    quote_at > 0
        && matches!(bytes[quote_at - 1], b'e' | b'E')
        && (quote_at < 2 || !is_identifier_continue(bytes[quote_at - 2]))
}

fn dollar_delimiter(sql: &str, start: usize) -> Option<&str> {
    let bytes = sql.as_bytes();
    if start > 0 && is_identifier_continue(bytes[start - 1]) {
        return None;
    }
    if bytes.get(start) != Some(&b'$') {
        return None;
    }
    let mut cursor = start + 1;
    if bytes.get(cursor) == Some(&b'$') {
        cursor += 1;
        return Some(&sql[start..cursor]);
    }
    if !bytes.get(cursor).copied().is_some_and(is_identifier_start) {
        return None;
    }
    cursor += 1;
    while bytes
        .get(cursor)
        .copied()
        .is_some_and(is_dollar_tag_continue)
    {
        cursor += 1;
    }
    if bytes.get(cursor) != Some(&b'$') {
        return None;
    }
    cursor += 1;
    Some(&sql[start..cursor])
}

fn skip_dollar_quoted(bytes: &[u8], start: usize, delimiter: &str) -> Option<usize> {
    let delimiter = delimiter.as_bytes();
    let mut cursor = start + delimiter.len();
    while cursor < bytes.len() {
        if bytes[cursor..].starts_with(delimiter) {
            return Some(cursor + delimiter.len());
        }
        cursor += 1;
    }
    None
}

const fn is_identifier_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte >= 0x80
}

const fn is_identifier_continue(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$' || byte >= 0x80
}

const fn is_dollar_tag_continue(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    Word,
    QuotedIdentifier,
    Literal,
    Symbol,
}

#[derive(Debug, Clone, Copy)]
pub struct Token<'a> {
    pub text: &'a str,
    pub start: usize,
    pub kind: TokenKind,
}

impl Token<'_> {
    #[must_use]
    pub fn is_word(self, word: &str) -> bool {
        self.kind == TokenKind::Word && self.text.eq_ignore_ascii_case(word)
    }

    #[must_use]
    pub fn is_symbol(self, symbol: &str) -> bool {
        self.kind == TokenKind::Symbol && self.text == symbol
    }
}

/// Splits SQL into tokens; `None` when a string, identifier or comment is not terminated.
#[must_use]
pub fn tokenize(sql: &str) -> Option<Vec<Token<'_>>> {
    let bytes = sql.as_bytes();
    let mut tokens = Vec::new();
    let mut cursor = 0;
    while cursor < bytes.len() {
        if bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
            continue;
        }
        if bytes[cursor..].starts_with(b"--") {
            cursor = skip_line_comment(bytes, cursor + 2);
            continue;
        }
        if bytes[cursor..].starts_with(b"/*") {
            cursor = skip_block_comment(bytes, cursor)?;
            continue;
        }
        if bytes[cursor] == b'\'' {
            let escape = escape_string_starts_at(bytes, cursor);
            let start = if escape { cursor - 1 } else { cursor };
            if escape
                && tokens.last().is_some_and(|token: &Token<'_>| {
                    token.kind == TokenKind::Word
                        && token.start == start
                        && token.text.eq_ignore_ascii_case("E")
                })
            {
                tokens.pop();
            }
            cursor = skip_quoted(sql, cursor, b'\'', escape)?;
            tokens.push(Token {
                text: &sql[start..cursor],
                start,
                kind: TokenKind::Literal,
            });
            continue;
        }
        if bytes[cursor] == b'"' {
            let start = cursor;
            cursor = skip_quoted(sql, cursor, b'"', false)?;
            tokens.push(Token {
                text: &sql[start..cursor],
                start,
                kind: TokenKind::QuotedIdentifier,
            });
            continue;
        }
        let delimiter = if bytes[cursor] == b'$' {
            dollar_delimiter(sql, cursor)
        } else {
            None
        };
        if let Some(delimiter) = delimiter {
            let start = cursor;
            cursor = skip_dollar_quoted(bytes, cursor, delimiter)?;
            tokens.push(Token {
                text: &sql[start..cursor],
                start,
                kind: TokenKind::Literal,
            });
            continue;
        }
        if is_identifier_start(bytes[cursor]) {
            let start = cursor;
            cursor += 1;
            while bytes
                .get(cursor)
                .copied()
                .is_some_and(is_identifier_continue)
            {
                cursor += 1;
            }
            tokens.push(Token {
                text: &sql[start..cursor],
                start,
                kind: TokenKind::Word,
            });
            continue;
        }

        let start = cursor;
        cursor += sql[cursor..].chars().next()?.len_utf8();
        tokens.push(Token {
            text: &sql[start..cursor],
            start,
            kind: TokenKind::Symbol,
        });
    }
    Some(tokens)
}

#[cfg(kani)]
mod verification;

#[cfg(test)]
mod tests {
    use super::split_statements;

    #[test]
    fn splits_only_on_semicolons_outside_quotes_and_comments() {
        let sql = "SELECT ';', E'it\\'s; fine', \"semi;colon\"; /* a; /* nested; */ done */ SELECT 2; -- ;\nSELECT 3";
        let spans = split_statements(sql);
        assert_eq!(spans.len(), 3);
        assert_eq!(spans[0].text, "SELECT ';', E'it\\'s; fine', \"semi;colon\"");
        assert!(spans[1].text.contains("nested;"));
        assert_eq!(spans[2].text, "-- ;\nSELECT 3");
        assert_eq!(
            spans.iter().map(|span| span.index).collect::<Vec<_>>(),
            [0, 1, 2]
        );
    }

    #[test]
    fn splitter_handles_lexical_edge_cases_table_driven() {
        let cases: &[(&str, &[&str])] = &[
            ("SELECT ';'; SELECT 2", &["SELECT ';'", "SELECT 2"]),
            (
                r"SELECT E'it\'s; fine'; SELECT 2",
                &[r"SELECT E'it\'s; fine'", "SELECT 2"],
            ),
            (r"SELECT E'\''; SELECT 2", &[r"SELECT E'\''", "SELECT 2"]),
            (
                "DO $tag$ BEGIN PERFORM ';'; END $tag$; SELECT 2",
                &["DO $tag$ BEGIN PERFORM ';'; END $tag$", "SELECT 2"],
            ),
            (
                "SELECT foo$tag$bar; SELECT 2",
                &["SELECT foo$tag$bar", "SELECT 2"],
            ),
            (
                "/* outer; /* nested; */ end */ SELECT 1; SELECT 2",
                &["/* outer; /* nested; */ end */ SELECT 1", "SELECT 2"],
            ),
        ];
        for (sql, expected) in cases {
            let actual = split_statements(sql)
                .into_iter()
                .map(|span| span.text)
                .collect::<Vec<_>>();
            assert_eq!(actual.as_slice(), *expected, "{sql}");
        }
    }

    #[test]
    fn splits_dollar_quoted_bodies_with_tags() {
        let spans = split_statements("DO $tag$ BEGIN PERFORM ';'; END $tag$; SELECT $$x;y$$;");
        assert_eq!(spans.len(), 2);
        assert!(spans[0].text.contains("PERFORM ';'"));
        assert_eq!(spans[1].text, "SELECT $$x;y$$");
    }

    #[test]
    fn ignores_comment_only_and_empty_statements_and_tracks_byte_offsets() {
        let sql = "; -- empty;\n /* only /* nested */ comment */ ;\nSELECT 'é';";
        let spans = split_statements(sql);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].index, 0);
        assert_eq!(&sql[spans[0].start_offset..], "SELECT 'é';");
    }
}
