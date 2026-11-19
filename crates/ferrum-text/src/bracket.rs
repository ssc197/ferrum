//! Bracket matching by scanning the rope with nesting (no syntax awareness).

use crate::buffer::Buffer;

/// Default maximum number of bytes scanned in either direction.
pub const MAX_BRACKET_SCAN: usize = 256 * 1024;

const PAIRS: [(u8, u8); 3] = [(b'(', b')'), (b'[', b']'), (b'{', b'}')];

/// Find the bracket adjacent to `offset` (the one just before it first, then the
/// one at it) and its match. Returns `(bracket_offset, matching_offset)`.
pub fn matching_bracket(buf: &Buffer, offset: usize) -> Option<(usize, usize)> {
    matching_bracket_within(buf, offset, MAX_BRACKET_SCAN)
}

/// [`matching_bracket`] with an explicit scan limit in bytes.
pub fn matching_bracket_within(buf: &Buffer, offset: usize, max_scan: usize) -> Option<(usize, usize)> {
    let len = buf.len_bytes();
    let offset = offset.min(len);
    let rope = buf.rope();
    let mut candidates = [None, None];
    if offset > 0 {
        candidates[0] = Some(offset - 1);
    }
    if offset < len {
        candidates[1] = Some(offset);
    }
    for pos in candidates.into_iter().flatten() {
        let b = rope.byte(pos);
        if let Some(m) = match_from(buf, pos, b, max_scan) {
            return Some((pos, m));
        }
    }
    None
}

/// If the byte at `pos` is a bracket, scan for its partner.
fn match_from(buf: &Buffer, pos: usize, b: u8, max_scan: usize) -> Option<usize> {
    let rope = buf.rope();
    for (open, close) in PAIRS {
        if b == open {
            let mut depth = 0usize;
            let limit = pos.saturating_add(max_scan);
            for (i, c) in (pos + 1..).zip(rope.bytes_at(pos + 1)) {
                if i > limit {
                    return None;
                }
                if c == open {
                    depth += 1;
                } else if c == close {
                    if depth == 0 {
                        return Some(i);
                    }
                    depth -= 1;
                }
            }
            return None;
        }
        if b == close {
            let mut depth = 0usize;
            let mut it = rope.bytes_at(pos);
            let mut i = pos;
            let limit = pos.saturating_sub(max_scan);
            while let Some(c) = it.prev() {
                i -= 1;
                if i < limit {
                    return None;
                }
                if c == close {
                    depth += 1;
                } else if c == open {
                    if depth == 0 {
                        return Some(i);
                    }
                    depth -= 1;
                }
            }
            return None;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_nested() {
        let b = Buffer::from_str("fn f(a: [u8; (1)]) { g(\"é\") }");
        // cursor after '(' at 4 -> before-char is '(' at 4
        assert_eq!(matching_bracket(&b, 5), Some((4, 17)));
        assert_eq!(matching_bracket(&b, 4), Some((4, 17)));
        assert_eq!(matching_bracket(&b, 18), Some((17, 4)));
        let open_brace = b.text().find('{').unwrap();
        let close_brace = b.text().rfind('}').unwrap();
        assert_eq!(matching_bracket(&b, open_brace), Some((open_brace, close_brace)));
        assert_eq!(matching_bracket(&b, 1), None);
    }

    #[test]
    fn unbalanced_and_limit() {
        let b = Buffer::from_str("(((");
        assert_eq!(matching_bracket(&b, 1), None);
        let text = format!("({})", "x".repeat(100));
        let b = Buffer::from_str(&text);
        assert_eq!(matching_bracket_within(&b, 0, 10), None);
        assert_eq!(matching_bracket_within(&b, 0, 1000), Some((0, 101)));
        assert_eq!(matching_bracket_within(&b, 102, 1000), Some((101, 0)));
    }
}
