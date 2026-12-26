//! The prompt editor: multiline text, cursor movement by character, word and
//! line, kill/yank, and prompt history.
use super::text::{cw, width};

#[derive(Default)]
pub struct Input {
    pub text: String,
    /// Byte offset of the cursor.
    pub cursor: usize,
    history: Vec<String>,
    hist_pos: Option<usize>,
    draft: String,
    kill: String,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl Input {
    pub fn with_history(history: Vec<String>) -> Self {
        Input { history, ..Default::default() }
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn set(&mut self, s: &str) {
        self.text = s.to_string();
        self.cursor = self.text.len();
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.hist_pos = None;
    }

    /// Take the text (for sending) and remember it in the history.
    pub fn take(&mut self) -> String {
        let t = std::mem::take(&mut self.text);
        self.cursor = 0;
        self.hist_pos = None;
        self.draft.clear();
        if !t.trim().is_empty() && self.history.last() != Some(&t) {
            self.history.push(t.clone());
        }
        t
    }

    pub fn insert_str(&mut self, s: &str) {
        let s = s.replace("\r\n", "\n").replace('\r', "\n").replace('\t', "    ");
        let s: String = s.chars().filter(|c| *c == '\n' || !c.is_control()).collect();
        self.text.insert_str(self.cursor, &s);
        self.cursor += s.len();
        self.hist_pos = None;
    }

    pub fn insert(&mut self, c: char) {
        self.text.insert(self.cursor, c);
        self.cursor += c.len_utf8();
        self.hist_pos = None;
    }

    fn prev_boundary(&self, i: usize) -> usize {
        self.text[..i].char_indices().next_back().map(|(j, _)| j).unwrap_or(0)
    }

    fn next_boundary(&self, i: usize) -> usize {
        self.text[i..].chars().next().map(|c| i + c.len_utf8()).unwrap_or(i)
    }

    pub fn backspace(&mut self) {
        if self.cursor > 0 {
            let p = self.prev_boundary(self.cursor);
            self.text.replace_range(p..self.cursor, "");
            self.cursor = p;
        }
    }

    pub fn delete(&mut self) {
        if self.cursor < self.text.len() {
            let n = self.next_boundary(self.cursor);
            self.text.replace_range(self.cursor..n, "");
        }
    }

    pub fn left(&mut self) {
        self.cursor = self.prev_boundary(self.cursor);
    }

    pub fn right(&mut self) {
        self.cursor = self.next_boundary(self.cursor);
    }

    pub fn word_left(&mut self) {
        let before: Vec<(usize, char)> = self.text[..self.cursor].char_indices().collect();
        let mut k = before.len();
        while k > 0 && !is_word(before[k - 1].1) {
            k -= 1;
        }
        while k > 0 && is_word(before[k - 1].1) {
            k -= 1;
        }
        self.cursor = before.get(k).map(|(i, _)| *i).unwrap_or(if k == 0 { 0 } else { self.cursor });
    }

    pub fn word_right(&mut self) {
        let mut i = self.cursor;
        let mut it = self.text[i..].chars().peekable();
        while let Some(&c) = it.peek() {
            if is_word(c) {
                break;
            }
            i += c.len_utf8();
            it.next();
        }
        while let Some(&c) = it.peek() {
            if !is_word(c) {
                break;
            }
            i += c.len_utf8();
            it.next();
        }
        self.cursor = i;
    }

    fn line_start(&self) -> usize {
        self.text[..self.cursor].rfind('\n').map(|i| i + 1).unwrap_or(0)
    }

    fn line_end(&self) -> usize {
        self.text[self.cursor..].find('\n').map(|i| self.cursor + i).unwrap_or(self.text.len())
    }

    pub fn home(&mut self) {
        self.cursor = self.line_start();
    }

    pub fn end(&mut self) {
        self.cursor = self.line_end();
    }

    pub fn kill_to_start(&mut self) {
        let s = self.line_start();
        if s == self.cursor && s > 0 {
            // At the start of a line: join with the previous one.
            self.backspace();
            return;
        }
        self.kill = self.text[s..self.cursor].to_string();
        self.text.replace_range(s..self.cursor, "");
        self.cursor = s;
    }

    pub fn kill_to_end(&mut self) {
        let e = self.line_end();
        if e == self.cursor {
            self.delete();
            return;
        }
        self.kill = self.text[self.cursor..e].to_string();
        self.text.replace_range(self.cursor..e, "");
    }

    pub fn kill_word_back(&mut self) {
        let end = self.cursor;
        self.word_left();
        self.kill = self.text[self.cursor..end].to_string();
        self.text.replace_range(self.cursor..end, "");
    }

    pub fn kill_word_forward(&mut self) {
        let start = self.cursor;
        self.word_right();
        self.kill = self.text[start..self.cursor].to_string();
        self.text.replace_range(start..self.cursor, "");
        self.cursor = start;
    }

    pub fn yank(&mut self) {
        let k = self.kill.clone();
        self.insert_str(&k);
    }

    /// Display column of the cursor within its logical line.
    fn col(&self) -> usize {
        width(&self.text[self.line_start()..self.cursor])
    }

    fn move_to_col(&mut self, line_start: usize, col: usize) {
        let mut w = 0;
        let mut i = line_start;
        for c in self.text[line_start..].chars() {
            if c == '\n' || w + cw(c) > col {
                break;
            }
            w += cw(c);
            i += c.len_utf8();
        }
        self.cursor = i;
    }

    /// Move up a line; false when already on the first line.
    pub fn up(&mut self) -> bool {
        let s = self.line_start();
        if s == 0 {
            return false;
        }
        let col = self.col();
        let prev_start = self.text[..s - 1].rfind('\n').map(|i| i + 1).unwrap_or(0);
        self.move_to_col(prev_start, col);
        true
    }

    /// Move down a line; false when already on the last line.
    pub fn down(&mut self) -> bool {
        let e = self.line_end();
        if e >= self.text.len() {
            return false;
        }
        let col = self.col();
        self.move_to_col(e + 1, col);
        true
    }

    pub fn history_prev(&mut self) {
        if self.history.is_empty() {
            return;
        }
        let pos = match self.hist_pos {
            None => {
                self.draft = self.text.clone();
                self.history.len() - 1
            }
            Some(0) => return,
            Some(p) => p - 1,
        };
        self.hist_pos = Some(pos);
        self.text = self.history[pos].clone();
        self.cursor = self.text.find('\n').unwrap_or(self.text.len());
    }

    pub fn history_next(&mut self) {
        let Some(p) = self.hist_pos else { return };
        if p + 1 >= self.history.len() {
            self.hist_pos = None;
            self.text = std::mem::take(&mut self.draft);
        } else {
            self.hist_pos = Some(p + 1);
            self.text = self.history[p + 1].clone();
        }
        self.cursor = self.text.len();
    }

    /// Wrap into rows of `w` columns. Returns the rows (byte ranges into
    /// `text`) and the cursor's (row, col).
    pub fn layout(&self, w: usize) -> (Vec<(usize, usize)>, (usize, usize)) {
        let w = w.max(2);
        let mut rows = Vec::new();
        let mut cursor = (0, 0);
        let mut start = 0;
        let mut col = 0;
        let mut found = false;
        for (i, c) in self.text.char_indices() {
            if i == self.cursor {
                if col >= w {
                    rows.push((start, i));
                    start = i;
                    col = 0;
                }
                cursor = (rows.len(), col);
                found = true;
            }
            if c == '\n' {
                rows.push((start, i));
                start = i + 1;
                col = 0;
                continue;
            }
            let x = cw(c);
            if col + x > w {
                rows.push((start, i));
                start = i;
                col = 0;
            }
            col += x;
        }
        if !found {
            if col >= w {
                rows.push((start, self.text.len()));
                start = self.text.len();
                col = 0;
            }
            cursor = (rows.len(), col);
        }
        rows.push((start, self.text.len()));
        (rows, cursor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_and_words() {
        let mut i = Input::default();
        i.insert_str("hello big world");
        i.word_left();
        assert_eq!(&i.text[i.cursor..], "world");
        i.kill_word_back();
        assert_eq!(i.text, "hello world");
        i.yank();
        assert_eq!(i.text, "hello big world");
        i.home();
        i.kill_to_end();
        assert_eq!(i.text, "");
        i.insert_str("a\r\nb");
        assert_eq!(i.text, "a\nb");
    }

    #[test]
    fn vertical_movement_and_history() {
        let mut i = Input::with_history(vec!["old".into()]);
        i.insert_str("abc\nde");
        assert!(i.up());
        assert_eq!(i.cursor, 2);
        assert!(!i.up());
        assert!(i.down());
        assert_eq!(i.cursor, 6);
        let mut j = Input::with_history(vec!["one".into(), "two".into()]);
        j.insert_str("draft");
        j.history_prev();
        assert_eq!(j.text, "two");
        j.history_prev();
        assert_eq!(j.text, "one");
        j.history_next();
        j.history_next();
        assert_eq!(j.text, "draft");
    }

    #[test]
    fn layout_wraps_and_places_cursor() {
        let mut i = Input::default();
        i.insert_str("abcdef\ngh");
        let (rows, cur) = i.layout(4);
        assert_eq!(rows.len(), 3);
        assert_eq!(cur, (2, 2));
        i.cursor = 4;
        let (_, cur) = i.layout(4);
        assert_eq!(cur, (1, 0));
        let mut j = Input::default();
        j.insert_str("abcd");
        let (rows, cur) = j.layout(4);
        assert_eq!((rows.len(), cur), (2, (1, 0)));
    }
}
