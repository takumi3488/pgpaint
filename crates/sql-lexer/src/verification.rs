//! Kani proofs. Every input up to the stated length is covered, valid UTF-8 included.

use super::{
    PieceKind, dollar_delimiter, escape_string_starts_at, next_piece, skip_block_comment,
    skip_dollar_quoted, skip_line_comment, skip_quoted,
};

const LEN: usize = 6;

/// Any valid UTF-8 text of at most `N` bytes.
fn any_text<const N: usize>(buffer: &[u8; N]) -> &str {
    let len: usize = kani::any();
    kani::assume(len <= N);
    let text = std::str::from_utf8(&buffer[..len]);
    kani::assume(text.is_ok());
    text.unwrap_or_default()
}

#[kani::proof]
#[kani::unwind(9)]
fn line_comment_ends_at_a_newline_or_the_end() {
    let buffer: [u8; LEN] = kani::any();
    let sql = any_text(&buffer);
    let start: usize = kani::any();
    kani::assume(sql.is_char_boundary(start));

    let end = skip_line_comment(sql.as_bytes(), start);

    assert!(start <= end && end <= sql.len());
    assert!(sql.is_char_boundary(end));
    assert!(end == sql.len() || sql.as_bytes()[end] == b'\n');
    kani::cover!(end < sql.len());
}

#[kani::proof]
#[kani::unwind(10)]
fn block_comment_ends_after_its_terminator() {
    let bytes: [u8; 8] = kani::any();
    let start: usize = kani::any();
    kani::assume(start <= 6 && bytes[start] == b'/' && bytes[start + 1] == b'*');

    let end = skip_block_comment(&bytes, start);

    if let Some(end) = end {
        assert!(start + 4 <= end && end <= bytes.len());
        assert!(bytes[end - 2] == b'*' && bytes[end - 1] == b'/');
    }
    kani::cover!(end.is_none());
    kani::cover!(end == Some(8) && start == 0 && bytes[2] == b'/' && bytes[3] == b'*');
}

/// Reference for `skip_quoted`: quotes and backslashes never occur inside a multi-byte character,
/// so a byte-wise scan finds the same end.
fn quoted_end_bytewise(bytes: &[u8], quote_at: usize, quote: u8, escape: bool) -> Option<usize> {
    let mut literal_next = false;
    for index in quote_at + 1..bytes.len() {
        if literal_next {
            literal_next = false;
        } else if escape && bytes[index] == b'\\' {
            literal_next = true;
        } else if bytes[index] == quote {
            if bytes.get(index + 1) != Some(&quote) {
                return Some(index + 1);
            }
            literal_next = true;
        }
    }
    None
}

#[kani::proof]
#[kani::unwind(9)]
fn quoted_text_ends_after_an_unescaped_quote() {
    let buffer: [u8; LEN] = kani::any();
    let sql = any_text(&buffer);
    let bytes = sql.as_bytes();
    let quote = if kani::any() { b'\'' } else { b'"' };
    let escape: bool = kani::any();
    let quote_at: usize = kani::any();
    kani::assume(quote_at < bytes.len() && bytes[quote_at] == quote);

    let end = skip_quoted(sql, quote_at, quote, escape);

    assert!(end == quoted_end_bytewise(bytes, quote_at, quote, escape));
    if let Some(end) = end {
        assert!(quote_at + 2 <= end && end <= bytes.len());
        assert!(sql.is_char_boundary(end));
        assert!(bytes[end - 1] == quote);
        // A doubled quote never ends the text.
        assert!(bytes.get(end) != Some(&quote));
    }
    kani::cover!(end.is_none());
    kani::cover!(end == Some(LEN) && bytes[2] >= 0x80);
}

#[kani::proof]
#[kani::unwind(9)]
fn dollar_delimiter_is_a_complete_tag() {
    let buffer: [u8; LEN] = kani::any();
    let sql = any_text(&buffer);
    let bytes = sql.as_bytes();
    let start: usize = kani::any();
    kani::assume(start < bytes.len() && bytes[start] == b'$');

    let tag = dollar_delimiter(sql, start);

    if let Some(tag) = tag {
        let end = start + tag.len();
        assert!(tag.len() >= 2 && end <= bytes.len());
        assert!(sql.is_char_boundary(end));
        assert!(bytes[end - 1] == b'$');
        let inner: usize = kani::any();
        kani::assume(start < inner && inner < end - 1);
        assert!(bytes[inner] != b'$' && bytes[inner] != b';');
    }
    kani::cover!(tag.is_some_and(|tag| tag.len() == LEN && bytes[1] >= 0x80));
}

#[kani::proof]
#[kani::unwind(10)]
fn dollar_quoted_body_ends_at_the_first_delimiter() {
    let bytes: [u8; 8] = kani::any();
    let delimiter = if kani::any() { "$$" } else { "$a$" };

    let end = skip_dollar_quoted(&bytes, 0, delimiter);

    let body = delimiter.len();
    let earlier: usize = kani::any();
    kani::assume(body <= earlier && earlier <= bytes.len());
    let found = bytes[earlier..].starts_with(delimiter.as_bytes());
    match end {
        Some(end) => {
            assert!(2 * body <= end && end <= bytes.len());
            assert!(&bytes[end - body..end] == delimiter.as_bytes());
            assert!(!found || earlier >= end - body);
        }
        None => assert!(!found),
    }
    kani::cover!(end == Some(8));
    kani::cover!(end.is_none());
}

#[kani::proof]
fn escape_prefix_needs_its_own_e() {
    let bytes: [u8; 4] = kani::any();
    let quote_at: usize = kani::any();
    kani::assume(quote_at < bytes.len());

    let escape = escape_string_starts_at(&bytes, quote_at);

    if escape {
        assert!(quote_at > 0 && bytes[quote_at - 1].eq_ignore_ascii_case(&b'e'));
        // `name'...'` is not an escape string.
        assert!(quote_at < 2 || !bytes[quote_at - 2].is_ascii_alphanumeric());
    }
    kani::cover!(escape);
}

/// By induction over the pieces, `split_statements` terminates and slices only at character
/// boundaries: every piece moves the cursor forward to the next boundary.
#[kani::proof]
#[kani::unwind(7)]
fn every_piece_advances_to_a_character_boundary() {
    const SQL_LEN: usize = 4;
    let buffer: [u8; SQL_LEN] = kani::any();
    let sql = any_text(&buffer);
    let cursor: usize = kani::any();
    kani::assume(sql.is_char_boundary(cursor));

    let piece = next_piece(sql, cursor);

    assert!(piece.is_none() == (cursor == sql.len()));
    if let Some(piece) = piece {
        assert!(cursor < piece.end && piece.end <= sql.len());
        assert!(sql.is_char_boundary(piece.end));
        let separator = piece.kind == PieceKind::Separator;
        assert!(separator == (sql.as_bytes()[cursor] == b';'));
        assert!(!separator || piece.end == cursor + 1);
        kani::cover!(piece.end == SQL_LEN && cursor == 0 && sql.as_bytes()[2] == b';');
    }
}
