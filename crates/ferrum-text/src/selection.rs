//! Selections and multi-cursor selection sets.

use std::ops::Range;

use crate::buffer::{Buffer, TextEdit};

/// A selection: `anchor` is where it started, `head` is the moving end (the caret).
/// `goal_col` is the display column vertical movement tries to keep.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Selection {
    pub anchor: usize,
    pub head: usize,
    pub goal_col: Option<u32>,
}

impl Selection {
    #[inline]
    pub fn new(anchor: usize, head: usize) -> Self {
        Selection { anchor, head, goal_col: None }
    }

    /// An empty selection (caret) at `offset`.
    #[inline]
    pub fn cursor(offset: usize) -> Self {
        Selection::new(offset, offset)
    }

    #[inline]
    pub fn with_goal(mut self, goal: Option<u32>) -> Self {
        self.goal_col = goal;
        self
    }

    #[inline]
    pub fn start(&self) -> usize {
        self.anchor.min(self.head)
    }

    #[inline]
    pub fn end(&self) -> usize {
        self.anchor.max(self.head)
    }

    #[inline]
    pub fn range(&self) -> Range<usize> {
        self.start()..self.end()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    /// Head is before anchor.
    #[inline]
    pub fn is_reversed(&self) -> bool {
        self.head < self.anchor
    }

    /// Transform through sequential edits. Carets stick to the right of text inserted
    /// at their position; non-empty selections do not grow at their start.
    pub fn map_through(&self, edits: &[TextEdit]) -> Selection {
        if self.is_empty() {
            let o = map_offset(self.head, edits, Bias::Right);
            return Selection::cursor(o);
        }
        let s = map_offset(self.start(), edits, Bias::Left);
        let e = map_offset(self.end(), edits, Bias::Right).max(s);
        if self.is_reversed() { Selection::new(e, s) } else { Selection::new(s, e) }
    }
}

/// Which side an offset sticks to when text is inserted exactly at it, or when the
/// range containing it is replaced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bias {
    Left,
    Right,
}

/// Map a byte offset through edits given in sequential (tree-sitter style) form.
pub fn map_offset(mut off: usize, edits: &[TextEdit], bias: Bias) -> usize {
    for e in edits {
        if off < e.start_byte {
            continue;
        }
        if off == e.start_byte {
            if e.old_end_byte == e.start_byte && bias == Bias::Right {
                off = e.new_end_byte;
            }
            continue;
        }
        if off < e.old_end_byte {
            off = match bias {
                Bias::Left => e.start_byte,
                Bias::Right => e.new_end_byte,
            };
            continue;
        }
        off = off - e.old_end_byte + e.new_end_byte;
    }
    off
}

/// A non-empty, sorted, non-overlapping set of selections with a primary one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectionSet {
    sels: Vec<Selection>,
    primary: usize,
}

impl Default for SelectionSet {
    fn default() -> Self {
        SelectionSet::cursor(0)
    }
}

impl SelectionSet {
    pub fn single(sel: Selection) -> Self {
        SelectionSet { sels: vec![sel], primary: 0 }
    }

    pub fn cursor(offset: usize) -> Self {
        SelectionSet::single(Selection::cursor(offset))
    }

    /// Build from arbitrary selections (sorted and merged). Empty input yields a
    /// caret at 0. `primary` is clamped.
    pub fn from_vec(sels: Vec<Selection>, primary: usize) -> Self {
        if sels.is_empty() {
            return SelectionSet::cursor(0);
        }
        let primary = primary.min(sels.len() - 1);
        let mut s = SelectionSet { sels, primary };
        s.normalize();
        s
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.sels.len()
    }

    /// Always false: a set holds at least one selection.
    #[inline]
    pub fn is_empty(&self) -> bool {
        false
    }

    #[inline]
    pub fn as_slice(&self) -> &[Selection] {
        &self.sels
    }

    #[inline]
    pub fn iter(&self) -> std::slice::Iter<'_, Selection> {
        self.sels.iter()
    }

    #[inline]
    pub fn primary(&self) -> Selection {
        self.sels[self.primary]
    }

    #[inline]
    pub fn primary_index(&self) -> usize {
        self.primary
    }

    pub fn set_primary(&mut self, index: usize) {
        self.primary = index.min(self.sels.len() - 1);
    }

    /// Replace the primary selection (keeps others).
    pub fn set_primary_selection(&mut self, sel: Selection) {
        self.sels[self.primary] = sel;
        self.normalize();
    }

    /// Add a selection and make it primary.
    pub fn push(&mut self, sel: Selection) {
        self.sels.push(sel);
        self.primary = self.sels.len() - 1;
        self.normalize();
    }

    /// Replace everything with a single selection.
    pub fn set_single(&mut self, sel: Selection) {
        self.sels.clear();
        self.sels.push(sel);
        self.primary = 0;
    }

    /// Replace all selections.
    pub fn replace(&mut self, sels: Vec<Selection>, primary: usize) {
        *self = SelectionSet::from_vec(sels, primary);
    }

    /// Drop all selections except the primary one.
    pub fn collapse_to_primary(&mut self) {
        let p = self.primary();
        self.set_single(p);
    }

    /// Mutable access to each selection; the set is re-normalized afterwards.
    pub fn update(&mut self, mut f: impl FnMut(&mut Selection)) {
        for s in &mut self.sels {
            f(s);
        }
        self.normalize();
    }

    /// Transform all selections through another participant's edits (collaboration):
    /// text inserted exactly at a caret lands after it, so the local user's next keys
    /// continue their own word instead of following the other's text.
    pub fn map_through_remote(&mut self, edits: &[TextEdit]) {
        if edits.is_empty() {
            return;
        }
        for s in &mut self.sels {
            *s = if s.is_empty() {
                Selection::cursor(map_offset(s.head, edits, Bias::Left))
            } else {
                s.map_through(edits)
            };
        }
        self.normalize();
    }

    /// Transform all selections through sequential edits (as returned by
    /// [`Buffer::edit`] / undo / redo).
    pub fn map_through(&mut self, edits: &[TextEdit]) {
        if edits.is_empty() {
            return;
        }
        for s in &mut self.sels {
            *s = s.map_through(edits);
        }
        self.normalize();
    }

    /// Clamp every selection into the buffer and onto char boundaries.
    pub fn clip(&mut self, buf: &Buffer) {
        for s in &mut self.sels {
            s.anchor = buf.clip_offset(s.anchor);
            s.head = buf.clip_offset(s.head);
        }
        self.normalize();
    }

    /// Sort and merge overlapping selections. Carets touching a selection merge
    /// into it; two adjacent non-empty selections stay separate.
    pub fn normalize(&mut self) {
        if self.sels.len() <= 1 {
            self.primary = 0;
            return;
        }
        let sorted = self.sels.windows(2).all(|w| {
            let (a, b) = (w[0], w[1]);
            a.end() < b.start() || (a.end() == b.start() && !a.is_empty() && !b.is_empty())
        });
        if sorted {
            return;
        }
        let mut items: Vec<(Selection, bool)> = self
            .sels
            .iter()
            .enumerate()
            .map(|(i, s)| (*s, i == self.primary))
            .collect();
        items.sort_by_key(|(s, _)| (s.start(), s.end()));
        let mut out: Vec<(Selection, bool)> = Vec::with_capacity(items.len());
        for (s, p) in items {
            if let Some((last, lp)) = out.last_mut() {
                let overlaps = s.start() < last.end()
                    || (s.start() == last.end() && (s.is_empty() || last.is_empty()));
                if overlaps {
                    let start = last.start();
                    let end = last.end().max(s.end());
                    let reversed = if last.is_empty() { s.is_reversed() } else { last.is_reversed() };
                    let goal = if *lp { last.goal_col } else if p { s.goal_col } else { last.goal_col };
                    *last = if reversed { Selection::new(end, start) } else { Selection::new(start, end) }
                        .with_goal(if start == end { goal } else { None });
                    *lp |= p;
                    continue;
                }
            }
            out.push((s, p));
        }
        self.primary = out.iter().position(|(_, p)| *p).unwrap_or(0);
        self.sels = out.into_iter().map(|(s, _)| s).collect();
    }
}

impl<'a> IntoIterator for &'a SelectionSet {
    type Item = &'a Selection;
    type IntoIter = std::slice::Iter<'a, Selection>;
    fn into_iter(self) -> Self::IntoIter {
        self.sels.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Buffer;

    #[test]
    fn normalize_merges() {
        let s = SelectionSet::from_vec(
            vec![Selection::new(10, 15), Selection::cursor(3), Selection::new(12, 20), Selection::cursor(3)],
            2,
        );
        assert_eq!(s.as_slice(), &[Selection::cursor(3), Selection::new(10, 20)]);
        assert_eq!(s.primary_index(), 1);
        // adjacent non-empty stay apart, caret touching merges
        let s = SelectionSet::from_vec(vec![Selection::new(0, 2), Selection::new(2, 4), Selection::cursor(4)], 0);
        assert_eq!(s.as_slice(), &[Selection::new(0, 2), Selection::new(2, 4)]);
        let s = SelectionSet::from_vec(vec![Selection::new(8, 2), Selection::new(5, 9)], 0);
        assert_eq!(s.as_slice(), &[Selection::new(9, 2)]);
    }

    #[test]
    fn map_through_edits() {
        let mut b = Buffer::from_str("hello world");
        let mut sels = SelectionSet::from_vec(
            vec![Selection::cursor(0), Selection::new(6, 11), Selection::cursor(5)],
            0,
        );
        // insert at 0, replace "o w" (4..7) with "OOO W"
        let edits = b.edit(&[(0..0, ">>"), (4..7, "OOO W")]);
        assert_eq!(b.text(), ">>hellOOO World");
        sels.map_through(&edits);
        // caret at 0 sticks right of the insertion; caret 5 was inside the replaced
        // range (right bias -> end of replacement, 11) and is then swallowed by the
        // selection 6..11 whose start maps to the replacement start (left bias).
        assert_eq!(sels.as_slice(), &[Selection::cursor(2), Selection::new(6, 15)]);
    }

    #[test]
    fn map_offset_cases() {
        let mut b = Buffer::from_str("abcdef");
        let edits = b.edit(&[(2..4, "")]);
        assert_eq!(map_offset(1, &edits, Bias::Right), 1);
        assert_eq!(map_offset(3, &edits, Bias::Right), 2);
        assert_eq!(map_offset(5, &edits, Bias::Left), 3);
        let edits = b.edit(&[(1..1, "XY")]);
        assert_eq!(map_offset(1, &edits, Bias::Left), 1);
        assert_eq!(map_offset(1, &edits, Bias::Right), 3);
    }
}
