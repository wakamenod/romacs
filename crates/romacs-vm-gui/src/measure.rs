//! The VM's host layout hook (ledger/divergences VM2-WTPS1) over the engine
//! that paints: `window-text-pixel-size', `pos-visible-in-window-p' and
//! `posn-at-point' measure a displayed window with the fonts, advances
//! and row heights the painter uses, inside the call, presenting nothing.
use std::{cell::RefCell, rc::Rc};

pub struct Host {
    pub engine: Rc<RefCell<romacs_layout::LayoutEngine>>,
}

impl romacs_vm::LayoutHost for Host {
    fn measure(&mut self, input: &romacs_layout_input::MeasureInput, columns: &dyn romacs_layout_input::Columns) -> Result<romacs_layout_input::Measured, String> {
        // Lisp runs only between paints, never inside one.
        let mut engine = self.engine.try_borrow_mut().map_err(|_| "the layout engine is painting".to_owned())?;
        engine.measure(input, columns)
    }
    fn measure_band(&mut self, input: &romacs_layout_input::MeasureInput, columns: &dyn romacs_layout_input::Columns) -> Result<Vec<f32>, String> {
        let mut engine = self.engine.try_borrow_mut().map_err(|_| "the layout engine is painting".to_owned())?;
        engine.measure_band(input, columns)
    }
    fn lay_out(&mut self, frame: &romacs_layout_input::FrameSnapshot, columns: &dyn romacs_layout_input::Columns) -> Result<Vec<romacs_vm::WindowEnd>, String> {
        let mut engine = self.engine.try_borrow_mut().map_err(|_| "the layout engine is painting".to_owned())?;
        engine.lay_out(frame, columns)
    }
    fn query(&mut self, view: &dyn romacs_layout_input::TextView, ctx: &romacs_layout_input::WindowCtx<'_>, columns: &dyn romacs_layout_input::Columns, query: romacs_layout_input::Query) -> Result<romacs_layout_input::Reply, String> {
        let mut engine = self.engine.try_borrow_mut().map_err(|_| "the layout engine is painting".to_owned())?;
        engine.query(view, ctx, columns, query)
    }
}

/// The frame's character cell, line height and column width, in the
/// default face, from the engine that paints.
pub fn frame_cell(vm: &romacs_vm::Vm, engine: &RefCell<romacs_layout::LayoutEngine>) -> Result<(u32, u32), String> {
    let face = vm.display_default_face()?;
    engine.borrow_mut().frame_metrics(&face)
}

#[cfg(test)]
mod tests {
    //! The VM's answers for a displayed window against the host's real
    //! layout of it: every position's glyph and cursor, every row's width
    //! and height, and the mode-line band, for text in several fonts,
    //! sizes and widths. What the host does not lay out as GNU displays
    //! it answers as the host paints it.
    use super::*;
    use romacs_display_protocol::{FrameGlyph, frame_glyphs::GlyphRowRole};
    use romacs_vm::Vm;

    mod line_move;
    mod long_line;

    struct Hosted { vm: Vm, engine: Rc<RefCell<romacs_layout::LayoutEngine>>, width: u32, height: u32 }

    fn hosted() -> Hosted { hosted_with(None) }

    fn hosted_with(size: Option<(u32, u32)>) -> Hosted { hosted_in(size, None) }

    /// `hosted', on a frame of SIZE pixels where given, else 60 columns by
    /// 20 lines, its default face's font FAMILY's where given. Romacs's own
    /// fonts are registered first, as the GUI registers them before its
    /// first frame: Fontconfig's application fonts are the process's, so
    /// no answer depends on whether a test before this one registered them.
    fn hosted_in(size: Option<(u32, u32)>, family: Option<&str>) -> Hosted {
        static FONTS: std::sync::Once = std::sync::Once::new();
        FONTS.call_once(|| assert_eq!(crate::fonts::register_bundled_fonts(), Vec::<String>::new()));
        let engine = Rc::new(RefCell::new(romacs_layout::LayoutEngine::new().unwrap()));
        let mut vm = Vm::new();
        crate::startup::initialize(&mut vm).unwrap();
        if let Some(family) = family {
            vm.eval_source(&format!("(internal-set-lisp-face-attribute 'default :family {family:?} (selected-frame))")).unwrap();
        }
        // As the GUI does after startup Lisp chose the default face.
        let (line, column) = romacs_layout::frame_metrics(&vm.display_default_face().unwrap()).unwrap();
        let (width, height) = size.unwrap_or((column * 60, line * 20));
        vm.set_frame_geometry(width, height, line, column).unwrap();
        vm.set_layout_host(Some(Box::new(Host { engine: engine.clone() })));
        vm.eval_source(r#"(progn
          (defface hosted-big '((t :height 280)) "Taller.")
          (defface hosted-small '((t :height 90)) "Shorter.")
          (defface hosted-sans '((t :family "Sans")) "Proportional.")
          (set-buffer (get-buffer-create "hosted")) (set-window-buffer nil (current-buffer))
          (setq romacs-display-check t))"#).unwrap();
        let mut hosted = Hosted { vm, engine, width, height };
        hosted.paint();
        hosted
    }

    /// The host's layout of the frame, the selected window's cursor and
    /// that window's id and height.
    struct Paint { glyphs: Vec<(char, f32, f32, f32, f32, GlyphRowRole)>, cursor: Option<(f32, f32, f32, f32)>, window_width: u32, window_height: u32,
        rows: Vec<romacs_layout_input::Row> }

    impl Hosted {
        fn eval(&mut self, source: &str) -> String {
            let probe = format!("(condition-case e {source} (error (list 'signal e)))");
            let value = self.vm.eval_source(&probe).unwrap_or_else(|e| panic!("{source}: {e}")).display().unwrap();
            assert!(!value.starts_with("(signal "), "{source}: {value}");
            value
        }
        fn paint(&mut self) -> Paint {
            let snapshot = self.vm.frame_snapshot(self.width, self.height).unwrap();
            // `romacs-display-check': each window the snapshot reused shows what a full build would.
            assert_eq!(self.eval("(cdr (assq 'check-mismatches (romacs--display-stats)))"), "0", "{:?}", self.vm.take_display_diagnostics());
            let window = &snapshot.windows[0];
            let (id, window_width, window_height) = (window.snapshot.id, window.snapshot.width, window.snapshot.height);
            let color = romacs_display_protocol::Color::from_pixel(0xffffff);
            let (frame, ends) = self.engine.borrow_mut().layout_frame(&std::rc::Rc::new(snapshot.clone()), 1, Some((id, color))).unwrap();
            self.vm.display_apply_layout(&ends).unwrap();
            // A TAB's stretch stands for it as '\t'.
            let glyphs = frame.glyph_list().iter().filter_map(|g| match g {
                FrameGlyph::Char { window_id, char, x, y, width, height, row_role, .. } if window_id.get() == id as i64 =>
                    Some((*char, *x, *y, *width, *height, *row_role)),
                FrameGlyph::Stretch { window_id, x, y, width, height, row_role, .. } if window_id.get() == id as i64 =>
                    Some(('\t', *x, *y, *width, *height, *row_role)),
                _ => None,
            }).collect();
            let cursor = frame.window_cursors.iter().find(|c| c.window_id.get() == id as i64).map(|c| (c.x, c.y, c.width, c.height));
            let rows = ends.iter().find(|e| e.id == id).map(|e| e.rows.clone()).unwrap_or_default();
            Paint { glyphs, cursor, window_width, window_height, rows }
        }
    }

    fn cons(x: f32, y: f32) -> String { format!("({} . {})", x as i64, y as i64) }

    /// Evaluate INSERT, which inserts the text under test (without `\\'
    /// or `$', the continuation and truncation glyphs), add a sentinel
    /// line, and compare the VM's answers with the host's layout, which
    /// automatic hscrolling does not move as point goes along.
    fn agree(h: &mut Hosted, insert: &str) {
        let text = h.eval(&format!("(progn (setq auto-hscroll-mode nil) (erase-buffer) {insert} (prog1 (buffer-string) (insert \"\\n#\") (goto-char 1) (set-window-start nil 1)))"));
        let text: String = h.vm.eval_source(&format!("(substring-no-properties {text})")).unwrap().display().unwrap();
        let text: String = serde_json::from_str(&text).unwrap();
        assert!(!text.contains(['\\', '$', '»', '…']), "{text:?}");
        let end = text.chars().count() + 1;
        let paint = h.paint();
        let text_glyphs = || paint.glyphs.iter().filter(|g| g.5 == GlyphRowRole::Text);
        // The continuation and truncation glyphs (`»' and `…' where the
        // case's display table sets them), and GNU's last_visible_x: the
        // text area less a column for them, whatever their width.
        let mark = |c: char| matches!(c, '\\' | '$' | '»' | '…');
        let last_visible = paint.window_width as f32 - h.eval("(frame-char-width)").parse::<f32>().unwrap();
        let mut painted = text_glyphs().filter(|g| !mark(g.0)).peekable();
        // Each position's cursor, if the host shows it, and the painted
        // glyph of each character.
        let (mut at, mut previous) = (vec![], None);
        for (index, ch) in text.chars().chain("\n#".chars()).enumerate() {
            let pos = index + 1;
            h.eval(&format!("(goto-char {pos})"));
            // Past a truncation the cursor stays where the row's last
            // glyph ends (GNU's glyph_after): that position is not shown.
            let painted_cursor = h.paint().cursor;
            let cursor = painted_cursor.filter(|c| previous.is_none_or(|p: (f32, f32, f32, f32)| (p.0, p.1) != (c.0, c.1)));
            previous = painted_cursor;
            let glyph = if ch == '\n' || cursor.is_none() { None }
                else { painted.next_if(|g| (g.1, g.2) == (cursor.unwrap().0, cursor.unwrap().1)) };
            if let Some(g) = glyph { assert_eq!(g.0, ch, "{text:?}: glyph {pos}"); }
            at.push((pos, ch, cursor, glyph.is_some()));
        }
        assert!(painted.next().is_none(), "{text:?}: every painted glyph is a character's");
        let mixed = text.chars().any(|c| c >= '\u{2e80}');
        let mut rows: Vec<f32> = at.iter().filter_map(|a| a.2.map(|c| c.1)).collect();
        rows.sort_by(f32::total_cmp);
        rows.dedup();
        for (index, &(pos, ch, cursor, glyph)) in at.iter().enumerate() {
            let posn = h.eval(&format!("(let ((p (posn-at-point {pos}))) (list (eq (car p) (selected-window)) (cdr p)))"));
            let visible = h.eval(&format!("(pos-visible-in-window-p {pos} nil t)"));
            // Past a truncation glyph the host shows nothing; GNU's
            // iterator still places the position (not compared).
            let Some((x, y, cursor_width, cursor_height)) = cursor else { continue };
            // On a row of fonts of several ascents the cursor sits on its
            // glyph and pos_visible_p reads the last glyph produced: those
            // answers are GNU's in fallback_rows_live.py.
            if mixed {
                assert!(visible.starts_with(&format!("({} ", x as i64)), "{text:?}: visible {pos}: {visible}");
                continue;
            }
            assert_eq!(visible, format!("({} {})", x as i64, y as i64), "{text:?}: visible {pos}");
            // A truncated row's last character is under its `$'.
            if !glyph && ch != '\n' { continue; }
            // Its size is the painted cursor's (GNU: the glyph's).
            let row = rows.iter().position(|&r| r == y).unwrap();
            let col = at[..index].iter().filter(|a| a.2.is_some_and(|c| c.1 == y)).count();
            let want = format!("(t ({pos} {} 0 nil {pos} ({col} . {row}) nil (0 . 0) {}))", cons(x, y), cons(cursor_width, cursor_height));
            assert_eq!(posn, want, "{text:?}: posn-at-point {pos} {ch:?}");
        }
        // Cursors say where rows are only on rows of one ascent.
        if mixed { return; }
        // A line is as wide as its newline's x, its widest row's glyphs when
        // continued (GNU: the last visible x under word-wrap too), or the
        // last visible x when truncated, and as tall as the next line's y
        // less its own.
        let y_at = |pos: usize| at[pos - 1].2.unwrap().1;
        let (mut start, mut widest) = (1, 0.0f32);
        for &(pos, _, cursor, _) in at.iter().filter(|a| a.1 == '\n') {
            let (x, y) = cursor.map_or((0.0, f32::NAN), |c| (c.0, c.1));
            let truncated = at[start - 1..pos].iter().any(|a| a.2.is_none() || !a.3 && a.1 != '\n');
            let pen = || text_glyphs().filter(|g| !mark(g.0) && (y_at(start)..=y).contains(&g.2)).map(|g| g.1 + g.3).fold(x, f32::max);
            let x = if truncated { last_visible } else if y != y_at(start) { pen() } else { x };
            widest = widest.max(x);
            // A truncated line measures its row alone (GNU's
            // window_text_pixel_size counts the row after it too).
            let height = y_at(pos + 1) - y_at(start);
            // An empty range measures nothing (GNU, and the batch cases).
            if pos != start { assert_eq!(h.eval(&format!("(window-text-pixel-size nil {start} {pos})")), cons(x, height), "{text:?}: line from {start}"); }
            start = pos + 1;
        }
        let whole = cons(widest, y_at(end + 1));
        assert_eq!(h.eval(&format!("(window-text-pixel-size nil nil {})", end + 1)), whole, "{text:?}: whole");
        assert_eq!(h.eval(&format!("(buffer-text-pixel-size nil nil nil nil nil {})", end + 1)), whole, "{text:?}: buffer");
        let band_y = paint.glyphs.iter().find(|g| g.5 == GlyphRowRole::ModeLine).map(|g| g.2).unwrap();
        let band = paint.window_height as f32 - band_y;
        assert_eq!(h.eval(&format!("(window-text-pixel-size nil nil {} nil nil t)", end + 1)), cons(widest, y_at(end + 1) + band), "{text:?}: mode line");
    }

    #[test]
    fn displayed_window_answers_agree_with_the_host_layout() {
        let mut h = hosted();
        h.eval("(put 'display-table 'char-table-extra-slots 18)");
        h.eval("(defun romacs-test-line-glyphs () (let ((table (make-char-table 'display-table))) (set-char-table-extra-slot table 0 ?…) (set-char-table-extra-slot table 1 ?») table))");
        for insert in [
            r#"(insert "abc\n\nde fgh\n  x")"#,
            r#"(insert "λx é → ü\n日本語テキスト\nmixed 日本 abc")"#,
            r#"(insert "")"#,
            r#"(insert "one\n")"#,
            r#"(insert "a" (propertize "BIG" 'face 'hosted-big) "b\nplain\n" (propertize "tiny" 'face 'hosted-small) "\nx")"#,
            r#"(insert (propertize "Proportional iiii WWWW" 'face 'hosted-sans) "\nmono iiii WWWW")"#,
            r#"(insert (propertize "x" 'face '(hosted-big)) "\n" (propertize "日本" 'face 'hosted-big))"#,
            // TABs stop at multiples of `tab-width' spaces of their face,
            // counted from the line start in pixels.
            r#"(insert "\ta\tbc\n12345678\tz\n1234567\tq\n\t\t")"#,
            r#"(setq tab-width 3) (insert "ab\tc\t\td\nλ\t日本\tx")"#,
            r#"(insert (propertize "iii\tW\tx" 'face 'hosted-sans) "\n" (propertize "a\tb" 'face 'hosted-big) "\tc")"#,
            // Lines wider than the window continue on the next row, from
            // its left edge; TABs stop as from the line's start. The window
            // is half the frame: 29 columns of text before the `\\'.
            r#"(setq truncate-partial-width-windows nil) (insert (make-string 150 ?x) "\nshort\n" (make-string 28 ?y) "\n" (make-string 29 ?z) "\n" (make-string 30 ?w))"#,
            r#"(insert "λόγος " (make-string 30 ?a) "\t" (make-string 20 ?b) "\tc\td")"#,
            r#"(insert (propertize (make-string 50 ?i) 'face 'hosted-sans) (propertize "WWW" 'face 'hosted-big) (make-string 40 ?m))"#,
            r#"(insert (make-string 57 ?q) "\t\t" (make-string 5 ?r))"#,
            // `word-wrap' breaks a row at its last whitespace, or at the
            // edge when a word fills it, as GNU's word wrap does.
            r#"(setq truncate-partial-width-windows nil word-wrap t) (insert "the quick brown fox jumps over the lazy dog and keeps running far away\n" (make-string 40 ?x) " tail\nshort line\n")"#,
            r#"(setq truncate-partial-width-windows nil word-wrap t) (insert "a  b   c    words  with  runs  of  spaces  between  them  all  the  way\tand\ttabs\ttoo here")"#,
            r#"(setq truncate-partial-width-windows nil word-wrap t) (insert "λόγος and 日本語 mixed " (propertize "BIG words" 'face 'hosted-big) " then plain words to wrap the row again and again")"#,
            // Truncated lines show to their `$' and hide the rest, here as
            // `truncate-partial-width-windows' asks of this window.
            r#"(setq truncate-partial-width-windows 50) (insert (make-string 40 ?t) "\nnext\n" (make-string 25 ?u) "\t" (make-string 3 ?v))"#,
            r#"(setq truncate-partial-width-windows nil truncate-lines t) (insert (make-string 33 ?t) "\nend")"#,
            // A display table's continuation and truncation characters
            // show in their place, word-wrapped or not.
            r#"(setq buffer-display-table (romacs-test-line-glyphs) truncate-partial-width-windows nil) (insert (make-string 70 ?x) "\nshort\n" (make-string 29 ?z))"#,
            r#"(setq buffer-display-table (romacs-test-line-glyphs) truncate-partial-width-windows nil word-wrap t) (insert "the quick brown fox jumps over the lazy dog and keeps running far away")"#,
            r#"(setq buffer-display-table (romacs-test-line-glyphs) truncate-partial-width-windows nil truncate-lines t) (insert (make-string 33 ?t) "\nend")"#,
        ] { agree(&mut h, &format!("(kill-local-variable 'tab-width) (kill-local-variable 'truncate-lines) (kill-local-variable 'buffer-display-table) (setq word-wrap nil) {insert}")); }
        // Not a cell grid: proportional advances differ per glyph, and a
        // taller face makes its row taller than the frame's line.
        h.eval(r#"(progn (erase-buffer) (insert (propertize "iW" 'face 'hosted-sans) "\n" (propertize "B" 'face 'hosted-big)))"#);
        h.paint();
        let i = h.eval("(car (nth 9 (posn-at-point 1)))");
        let w = h.eval("(car (nth 9 (posn-at-point 2)))");
        assert_ne!(i, w, "Sans advances");
        let line = h.eval("(frame-char-height)").parse::<i64>().unwrap();
        let tall = h.eval("(cdr (window-text-pixel-size nil 4 5))").parse::<i64>().unwrap();
        assert!(tall > line, "{tall} > {line}");
    }

    /// Redisplay keeps the window start exactly when point is on a row the
    /// start shows whole, as the iterator measures it over the host's
    /// layout (`pos-visible-in-window-p'), whether point moved or text
    /// changed; every paint then shows the cursor on a whole row.
    #[test]
    fn the_start_stays_exactly_while_point_shows_on_a_whole_row() {
        let mut h = hosted();
        h.eval(r#"(progn (setq truncate-partial-width-windows nil) (erase-buffer)
          (let ((i 0))
            (while (< i 50)
              (insert (format "line %d " i) (make-string (* 13 (% i 5)) ?x)
                      (if (= (% i 7) 3) (propertize "BIG" 'face 'hosted-big) "") "\n")
              (setq i (1+ i))))
          (goto-char 1) (set-window-start nil 1))"#);
        let first = h.paint();
        let band = first.glyphs.iter().find(|g| g.5 == GlyphRowRole::ModeLine).map(|g| g.2).unwrap();
        let steps = ["(forward-char 1)", "(forward-char 1)", "(forward-line 1)", "(insert \"abc\")",
                     "(insert \"\\n\")", "(delete-char -1)", "(insert (make-string 40 ?y))", "(backward-char 3)"];
        let (mut kept, mut moved) = (0, 0);
        for step in 0..400 {
            let form = steps[step % steps.len()];
            let start = h.eval(&format!("(progn (if (eobp) (goto-char 1) {form}) (window-start))"));
            let visible = h.eval("(pos-visible-in-window-p (point) nil t)");
            let whole = visible != "nil" && visible.split(' ').count() == 2;
            let paint = h.paint();
            let (_, y, _, height) = paint.cursor.expect("the selected window's cursor");
            assert!(y >= 0.0 && y + height <= band, "step {step} {form}: cursor at {y}+{height} past the text area {band}");
            let after = h.eval("(window-start)");
            assert_eq!(after == start, whole, "step {step} {form}: start {start} -> {after}, point visible {visible}");
            if whole { kept += 1 } else { moved += 1 }
        }
        assert!(kept > 300 && moved > 3, "kept {kept}, moved {moved}");
    }

    /// A start redisplay chooses from the painted rows puts point where
    /// GNU's do, as the display iterator measures them: with
    /// `scroll-conservatively' 101 on the last whole row going down and the
    /// first going up, and one row more would not show it whole; with 0,
    /// on the row GNU's recentring moves back to.
    #[test]
    fn a_new_start_puts_point_where_gnus_rules_do() {
        let mut h = hosted();
        h.eval(r#"(progn (setq truncate-partial-width-windows nil) (erase-buffer)
          (let ((i 0))
            (while (< i 120)
              (insert (format "line %d " i) (make-string (* 17 (% i 4)) ?x)
                      (if (= (% i 9) 4) (propertize "BIG" 'face 'hosted-big) "") "\n")
              (setq i (1+ i))))
          (goto-char 1) (set-window-start nil 1))"#);
        h.paint();
        let whole = |h: &mut Hosted, form: &str| {
            let visible = h.eval(&format!("(pos-visible-in-window-p {form} nil t)"));
            visible != "nil" && visible.split(' ').count() == 2
        };
        let line = h.eval("(frame-char-height)").parse::<i64>().unwrap();
        let body = h.eval("(window-body-height nil t)").parse::<i64>().unwrap();
        let mut scrolls = 0;
        for (conservative, far, step) in [(101, false, "(forward-line 1)"), (101, false, "(forward-line -1)"),
                                           (0, false, "(forward-line 7)"), (0, false, "(forward-line -9)"),
                                           (0, true, "(forward-line 25)"), (0, true, "(forward-line -27)")] {
            h.eval(&format!("(setq scroll-conservatively {conservative})"));
            for _ in 0..60 {
                let start = h.eval(&format!("(progn {step} (window-start))"));
                h.paint();
                if h.eval("(window-start)") == start { continue; }
                scrolls += 1;
                assert!(whole(&mut h, "(point)"), "{step}: point shows whole after the scroll");
                let row = h.eval("(save-excursion (vertical-motion 0) (point))");
                if far {
                    let y = h.eval("(nth 1 (pos-visible-in-window-p (point) nil t))").parse::<i64>().unwrap();
                    assert!((body / 2 - line * 2 / 3 <= y && y < body / 2 + 3 * line) || h.eval("(window-start)") == "1",
                        "{step}: row {row} at y {y} of {body}");
                } else if step.contains(" -") {
                    assert_eq!(h.eval("(window-start)"), row, "{step}: point on the first row");
                } else if h.eval("(text-property-any (window-start) (window-end nil t) 'face 'hosted-big)") == "nil" {
                    let up = h.eval("(save-excursion (goto-char (window-start)) (vertical-motion -1) (point))");
                    let shown = h.eval(&format!("(let ((s (window-start))) (set-window-start nil {up} t) (prog1 (pos-visible-in-window-p (point) nil t) (set-window-start nil s t)))"));
                    assert!(shown == "nil" || shown.split(' ').count() != 2, "{step}: start {up} shows point too: {shown}");
                }
            }
        }
        assert!(scrolls > 20, "{scrolls} scrolls");
    }

    /// A far jump under `scroll-conservatively` 101 puts point where GNU
    /// does, on the last whole row going down and the first going up, and
    /// redisplay lays out only the rows near point (`just_visible`), not
    /// every line the jump passed over.
    #[test]
    fn a_far_jump_lays_out_the_rows_near_point_only() {
        let mut h = hosted();
        h.eval(r#"(progn (setq truncate-partial-width-windows nil scroll-conservatively 101) (erase-buffer)
          (let ((i 0))
            (while (< i 3000)
              (insert (format "line %d " i) (make-string (* 13 (% i 5)) ?x)
                      (if (= (% i 11) 4) (propertize "BIG" 'face 'hosted-big) "") "\n")
              (setq i (1+ i))))
          (goto-char 1) (set-window-start nil 1))"#);
        h.paint();
        let whole = |h: &mut Hosted| {
            let visible = h.eval("(pos-visible-in-window-p (point) nil t)");
            visible != "nil" && visible.split(' ').count() == 2
        };
        let laid = |h: &mut Hosted| h.eval("(let ((s (romacs--display-stats))) (+ (cdr (assq 'lines-laid s)) (cdr (assq 'lines-served s))))")
            .parse::<u64>().unwrap();
        for (target, down) in [(2500, true), (2800, true), (900, false), (40, false), (2990, true)] {
            h.eval(&format!("(progn (goto-char 1) (forward-line {target}) (romacs--display-stats t))"));
            h.paint();
            let lines = laid(&mut h);
            assert!(whole(&mut h), "line {target}: point shows whole");
            // Bounded to the window's rows near point (not the 2,552 lines passed over).
            assert!(lines < 300, "line {target}: {lines} lines laid out to redisplay one jump");
            let row = h.eval("(save-excursion (vertical-motion 0) (point))");
            if down {
                // One row more above would not show point whole (`just_visible`
                // puts point on the last row).
                let up = h.eval("(save-excursion (goto-char (window-start)) (vertical-motion -1) (point))");
                let shown = h.eval(&format!("(let ((s (window-start))) (set-window-start nil {up} t) (prog1 (pos-visible-in-window-p (point) nil t) (set-window-start nil s t)))"));
                assert!(shown == "nil" || shown.split(' ').count() != 2, "line {target}: start {up} shows point too: {shown}");
            } else {
                assert_eq!(h.eval("(window-start)"), row, "line {target}: point on the first row");
            }
        }
    }

    /// View wrapper that counts every byte read through `TextView::slices`.
    struct CountingView<'a> {
        inner: &'a dyn romacs_layout_input::TextView,
        measured: &'a std::cell::Cell<usize>,
    }
    impl romacs_layout_input::TextView for CountingView<'_> {
        fn bounds(&self) -> std::ops::Range<usize> { self.inner.bounds() }
        fn slices<'a>(&'a self, range: std::ops::Range<usize>, out: &mut Vec<romacs_layout_input::Slice<'a>>) {
            self.measured.set(self.measured.get() + range.end.saturating_sub(range.start));
            self.inner.slices(range, out);
        }
        fn newline_after(&self, at: usize, limit: usize) -> Option<usize> { self.inner.newline_after(at, limit) }
        fn newline_before(&self, at: usize, limit: usize) -> Option<usize> { self.inner.newline_before(at, limit) }
        fn face_runs(&self, range: std::ops::Range<usize>, out: &mut Vec<romacs_layout_input::FaceRun>) { self.inner.face_runs(range, out); }
        fn floor_char_boundary(&self, at: usize) -> usize { self.inner.floor_char_boundary(at) }
        fn stretches(&self, range: std::ops::Range<usize>, out: &mut Vec<romacs_layout_input::Stretch>) { self.inner.stretches(range, out); }
        fn images(&self, range: std::ops::Range<usize>, out: &mut Vec<romacs_layout_input::InlineImage>) { self.inner.images(range, out); }
        fn wrap_flips(&self, range: std::ops::Range<usize>, out: &mut Vec<usize>) { self.inner.wrap_flips(range, out); }
    }

    /// The engine that paints, counting the characters it measures and
    /// the text it lays out for a question.
    struct Counting { host: Host, measured: Rc<std::cell::Cell<usize>> }
    impl romacs_vm::LayoutHost for Counting {
        fn measure(&mut self, input: &romacs_layout_input::MeasureInput, columns: &dyn romacs_layout_input::Columns) -> Result<romacs_layout_input::Measured, String> {
            self.measured.set(self.measured.get() + input.text.utf8.chars().count());
            romacs_vm::LayoutHost::measure(&mut self.host, input, columns)
        }
        fn lay_out(&mut self, frame: &romacs_layout_input::FrameSnapshot, columns: &dyn romacs_layout_input::Columns) -> Result<Vec<romacs_vm::WindowEnd>, String> {
            let text: usize = frame.windows.iter().map(|w| w.snapshot.text.utf8.chars().count()).sum();
            self.measured.set(self.measured.get() + text);
            romacs_vm::LayoutHost::lay_out(&mut self.host, frame, columns)
        }
        fn query(&mut self, view: &dyn romacs_layout_input::TextView, ctx: &romacs_layout_input::WindowCtx<'_>, columns: &dyn romacs_layout_input::Columns, query: romacs_layout_input::Query) -> Result<romacs_layout_input::Reply, String> {
            let wrapped = CountingView { inner: view, measured: &self.measured };
            romacs_vm::LayoutHost::query(&mut self.host, &wrapped, ctx, columns, query)
        }
    }

    #[test]
    fn pointer_hit_below_truncated_line_measures_only_visible_text() {
        let mut h = hosted();
        let measured = Rc::new(std::cell::Cell::new(0));
        h.vm.set_layout_host(Some(Box::new(Counting {
            host: Host { engine: h.engine.clone() },
            measured: measured.clone(),
        })));
        let mut differences = Vec::new();
        for preceding_rows in [0, 3] {
            let counts = [100_000, 10_000_000].map(|length| {
                h.eval(&format!(r#"(progn (erase-buffer) (setq truncate-lines t)
                  (dotimes (_ {preceding_rows}) (insert "before\n"))
                  (insert (make-string {length} ?x) "\nafter\n")
                  (goto-char 1) (set-window-start nil 1))"#));
                measured.set(0);
                let hit = h.eval(&format!(
                    "(nth 1 (posn-at-x-y 2 (+ 2 (* {} (frame-char-height))) (selected-window)))",
                    preceding_rows + 1
                ));
                let expected = (preceding_rows * 7 + length + 2).to_string();
                assert_eq!(hit, expected, "GNU hits the first character after the truncated line");
                measured.get()
            });
            if counts[0] != counts[1] {
                differences.push(format!(
                    "after {preceding_rows} rows: expected GNU tail-independent work, Romacs measured {counts:?}"
                ));
            }
        }
        assert!(differences.is_empty(), "{}", differences.join("\n"));
    }

    /// Asking about a position far below the window lays out the window
    /// and the row its bottom cuts, not the text between.
    #[test]
    fn a_far_position_lays_out_the_window_only() {
        for text in ["some ordinary prose text", "λ → ✻ prose — mixed"] {
            let mut costs = vec![];
            for lines in [300, 30_000] {
                let mut h = hosted();
                let measured = Rc::new(std::cell::Cell::new(0));
                h.vm.set_layout_host(Some(Box::new(Counting { host: Host { engine: h.engine.clone() }, measured: measured.clone() })));
                h.eval(&format!(r#"(progn (erase-buffer) (dotimes (i {lines}) (insert (format "line %06d of {text}\n" i)))
                  (goto-char 1) (set-window-start nil 1))"#));
                h.paint();
                for form in ["(pos-visible-in-window-p (point-max))", "(pos-visible-in-window-p (point-max) nil t)",
                             "(posn-at-point (point-max))", "(posn-at-point (/ (point-max) 2))", "(pos-visible-in-window-p t nil t)"] {
                    measured.set(0);
                    let answer = h.eval(form);
                    if form.contains("point-max") { assert_eq!(answer, "nil", "{text}: {form}"); }
                    costs.push((lines, form, measured.get()));
                }
            }
            let (near, far) = costs.split_at(costs.len() / 2);
            let over: Vec<_> = near.iter().zip(far).filter(|(n, f)| f.2 > 5_000 || f.2 > n.2 + 100).collect();
            assert!(over.is_empty(), "{text}: elements measured grow with the buffer: {over:?}");
        }
    }

    /// Keys from a queue, with no host events.
    struct Keys(std::collections::VecDeque<i64>);
    impl romacs_vm::HostInput for Keys {
        fn input_pending(&mut self) -> bool { !self.0.is_empty() }
        fn next_event(&mut self, _: Option<std::time::Duration>) -> Result<romacs_vm::HostEvent, String> {
            Ok(self.0.pop_front().map_or(romacs_vm::HostEvent::Timeout, |c| romacs_vm::HostEvent::Key(romacs_vm::CommandEvent::Character(c))))
        }
        fn redisplay(&mut self, _: romacs_vm::HostFrame<'_>) -> Result<Vec<romacs_vm::WindowEnd>, String> { Ok(vec![]) }
    }

    fn count_layout(vm: &mut Vm, engine: Rc<RefCell<romacs_layout::LayoutEngine>>) -> Rc<std::cell::Cell<usize>> {
        let measured = Rc::new(std::cell::Cell::new(0));
        vm.set_layout_host(Some(Box::new(Counting { host: Host { engine }, measured: measured.clone() })));
        measured
    }

    fn tail_cost(measured: &std::cell::Cell<usize>, work: impl FnOnce()) -> (usize, Option<u64>) {
        measured.set(0);
        let before = romacs_vm::host::instruction_count();
        work();
        let instructions = before.zip(romacs_vm::host::instruction_count()).map(|(a, b)| b - a);
        (measured.get(), instructions)
    }

    fn check_tail_scaling(label: &str, small: (usize, Option<u64>), large: (usize, Option<u64>)) {
        assert_eq!(small.0, large.0, "{label}: host measurements depend on tail length");
        if let (Some(small), Some(large)) = (small.1, large.1) {
            assert!(large <= small * 2, "{label}: retired instructions grew from {small} to {large}");
        }
    }

    #[test]
    fn truncated_tail_query_cost() {
        let mut h = hosted();
        let measured = count_layout(&mut h.vm, h.engine.clone());
        let mut results = Vec::new();
        for rows in [0, 8] {
            for size in [100 << 10, 10 << 20] {
                h.eval(&format!(r#"(progn (erase-buffer) (setq truncate-lines t romacs-display-check nil)
                  (dotimes (_ {rows}) (insert "above\n"))
                  (setq tail-start (point))
                  (insert (make-string {size} ?x) "\n")
                  (setq below (point)) (insert "below\nthird\n")
                  (goto-char 1) (set-window-start nil 1))"#));
                for form in ["(posn-at-point below)", "(pos-visible-in-window-p below nil t)",
                             "(progn (goto-char tail-start) (vertical-motion 1) (= (point) below))"] {
                    let cost = tail_cost(&measured, || assert_ne!(h.eval(form), "nil", "{form}"));
                    eprintln!("{rows} preceding rows, {size} bytes, {form}: {cost:?} (host elements, instructions)");
                    assert!(cost.0 > 0, "{form}: no hosted measurements");
                    results.push((rows, form, cost));
                }
            }
        }
        for pair in results.chunks_exact(6) {
            for ((rows, form, small), (_, _, large)) in pair[..3].iter().zip(&pair[3..]) {
                check_tail_scaling(&format!("{rows} preceding rows, {form}"), *small, *large);
                // Position lookup measures once for visibility and again
                // for the coordinates. The other queries walk the tail once.
                let walks = if form.starts_with("(posn-at-point") { 2 } else { 1 };
                let budget = walks * (16_384 + 128);
                assert!(large.0 <= budget, "{form}: {} elements exceed {walks} long-line batches", large.0);
            }
        }
    }

    /// Measuring text over a long truncated line reads what its row shows.
    #[test]
    fn truncated_tail_size_cost() {
        let mut h = hosted();
        let measured = count_layout(&mut h.vm, h.engine.clone());
        let costs: Vec<_> = [100 << 10, 10 << 20].into_iter().map(|size| {
            h.eval(&format!(r#"(progn (erase-buffer) (setq truncate-lines t romacs-display-check nil)
              (insert "above\n" (make-string {size} ?x) "\nbelow\n") (goto-char 1) (set-window-start nil 1))"#));
            let mut answer = String::new();
            let cost = tail_cost(&measured, || answer = h.eval("(window-text-pixel-size nil 1 (point-max))"));
            (answer, cost)
        }).collect();
        assert_eq!(costs[0].0, costs[1].0, "the same size whatever the tail");
        check_tail_scaling("window-text-pixel-size", costs[0].1, costs[1].1);
        assert!(costs[1].1.0 <= 16_384, "{costs:?}");
    }

    fn tail_command_costs(sizes: &[usize]) -> Vec<(usize, Option<u64>)> {
        let sizes = sizes.to_vec();
        std::thread::Builder::new().stack_size(64 << 20).spawn(move || {
            let mut vm = Vm::new();
            vm.set_frame_geometry(960, 800, 20, 10).unwrap();
            vm.set_display_host(Some(Box::new(crate::fonts::Display::new().unwrap())));
            crate::test_home::private_home(&mut vm, "truncated-tail-command");
            crate::startup::initialize_loadup(&mut vm, crate::startup::Launch::Loadup, None).unwrap();
            let engine = Rc::new(RefCell::new(romacs_layout::LayoutEngine::new().unwrap()));
            let measured = count_layout(&mut vm, engine);
            let mut costs = Vec::new();
            for size in sizes {
                vm.eval_source(&format!(r#"(progn (switch-to-buffer (get-buffer-create "truncated-tail"))
                  (buffer-disable-undo) (erase-buffer) (setq truncate-lines t line-move-visual t noninteractive nil)
                  (insert (make-string {size} ?x) "\nshort\n")
                  (goto-char 1) (set-window-start nil 1))"#)).unwrap();
                vm.display_apply_layout(&[]).unwrap();
                for (key, command, point) in [(14, "next-line", size + 2), (16, "previous-line", 1)] {
                    vm.set_host_input(Some(Box::new(Keys([key].into()))));
                    let cost = tail_cost(&measured, || {
                        let step = vm.host_command().unwrap();
                        assert!(step.signal.is_none(), "{step:?}");
                    });
                    assert_eq!(vm.eval_source("(list last-command (point))").unwrap().display().unwrap(),
                               format!("({command} {point})"));
                    eprintln!("{command}, {size} bytes: {cost:?} (host elements, instructions)");
                    assert!(cost.0 > 0, "{command}: no hosted measurements");
                    costs.push(cost);
                    vm.set_host_input(None);
                }
            }
            costs
        }).unwrap().join().unwrap()
    }

    #[test]
    fn truncated_tail_command_cost() {
        let costs = tail_command_costs(&[100 << 10, 10 << 20]);
        // A measurement's batch or a few (the command asks several times),
        // and no more for a longer line, for both C-n off and C-p onto it.
        assert!(costs[2].0 <= costs[0].0 && costs[0].0 < 6 * 16_400, "C-n: host measurements depend on tail length: {costs:?}");
        assert!(costs[3].0 <= costs[1].0 && costs[1].0 < 6 * 16_400, "C-p: host measurements depend on tail length: {costs:?}");
    }

    #[test]
    fn truncated_tail_short_commands() {
        let costs = tail_command_costs(&[160]);
        assert_eq!(costs.len(), 2);
    }

    /// C-x h M-w in the loaded-up session: M-w asks whether the mark, at
    /// the buffer's end, shows (`indicate-copied-region'), and lays out
    /// no more of a long buffer than of a short one.
    #[test]
    fn copying_the_whole_buffer_lays_out_the_window_only() {
        std::thread::Builder::new().stack_size(64 << 20).spawn(|| {
            let mut costs = vec![];
            for lines in [300, 30_000] {
                let mut vm = Vm::new();
                vm.set_frame_geometry(960, 800, 20, 10).unwrap();
                vm.set_display_host(Some(Box::new(crate::fonts::Display::new().unwrap())));
                crate::test_home::private_home(&mut vm, "copy-region");
                crate::startup::initialize_loadup(&mut vm, crate::startup::Launch::Loadup, None).unwrap();
                let engine = Rc::new(RefCell::new(romacs_layout::LayoutEngine::new().unwrap()));
                let measured = Rc::new(std::cell::Cell::new(0));
                vm.set_layout_host(Some(Box::new(Counting { host: Host { engine: engine.clone() }, measured: measured.clone() })));
                vm.eval_source(&format!(r#"(progn (switch-to-buffer (get-buffer-create "copied")) (buffer-disable-undo)
                  (dotimes (i {lines}) (insert (format "line %06d of some prose\n" i))) (goto-char 1) (set-window-start nil 1)
                  (setq transient-mark-mode t))"#)).unwrap();
                let snapshot = vm.frame_snapshot(960, 800).unwrap();
                let (_, ends) = engine.borrow_mut().layout_frame(&std::rc::Rc::new(snapshot.clone()), 1, None).unwrap();
                vm.display_apply_layout(&ends).unwrap();
                vm.set_host_input(Some(Box::new(Keys([24, 104, 134_217_847].into()))));
                assert!(vm.host_command().unwrap().signal.is_none());
                assert_eq!(vm.eval_source("(list (point) (= (mark t) (point-max)))").unwrap().display().unwrap(), "(1 t)");
                measured.set(0);
                let copied = vm.host_command().unwrap();
                assert!(copied.signal.is_none(), "{copied:?}");
                assert_eq!(vm.eval_source("(list last-command (= (length (current-kill 0)) (buffer-size)))").unwrap().display().unwrap(),
                           "(kill-ring-save t)");
                costs.push(measured.get());
                vm.set_host_input(None);
            }
            assert!(costs[0] > 0, "M-w asked whether the mark shows: {costs:?}");
            assert!(costs[1] < 5_000 && costs[1] <= costs[0] + 100, "elements measured by M-w grow with the buffer: {costs:?}");
        }).unwrap().join().unwrap();
    }

    /// The row the window's bottom cuts answers as it does in a taller
    /// window, and every later position not at all: a tall row, a wrapped
    /// line, a run of invisible text and overlay strings there.
    #[test]
    fn a_row_the_bottom_cuts_answers_as_in_a_taller_window() {
        let cases = [
            ("wrapped", r#"(dotimes (i 12) (insert (format "line %d\n" i)) (insert (make-string 150 ?w) "\n"))"#),
            ("truncated", r#"(progn (setq truncate-lines t) (dotimes (i 40) (insert (format "line %d " i) (make-string 80 ?t) "\n")))"#),
            ("tall", r#"(dotimes (i 40) (insert (format "line %d " i) (if (= (% i 3) 1) (propertize "BIG" 'face 'hosted-big) "") (make-string 70 ?x) "\n"))"#),
            ("invisible", r#"(progn (setq buffer-invisibility-spec '((hid . t)))
               (dotimes (i 40) (insert (format "line %d " i) (propertize (make-string 90 ?h) 'invisible (if (= (% i 2) 0) 'hid 'shown)) "\nnext\n")))"#),
            ("hidden-lines", r#"(progn (setq buffer-invisibility-spec '(hid))
               (dotimes (i 12) (insert (format "line %d\n" i)))
               (insert (propertize (let ((s "")) (dotimes (n 400) (setq s (concat s (format "%d\n" n)))) s) 'invisible 'hid))
               (dotimes (i 30) (insert (format "after %d\n" i))))"#),
            ("strings", r#"(dotimes (i 40) (insert (format "line %d text\n" i))
               (let ((o (make-overlay (- (point) 5) (- (point) 3))))
                 (overlay-put o (if (= (% i 2) 0) 'before-string 'after-string) "mark ")))"#),
            ("image", r#"(dotimes (i 40) (insert (format "line %d " i)
               (propertize "pic" 'display '(image :type svg :data "<svg xmlns='http://www.w3.org/2000/svg' width='40' height='70'><rect width='40' height='70'/></svg>"))
               (make-string 70 ?x) "\n"))"#),
            ("replaced", r#"(dotimes (i 40) (insert (format "line %d " i) (propertize "gone" 'display (if (= (% i 3) 0) "a\nb" "shown")) "end\n"))"#),
        ];
        let mut wrong = vec![];
        for (name, insert) in cases {
            let mut answers: Vec<Vec<String>> = vec![];
            let mut body = 0;
            for extra in [0, 400] {
                let (line, column) = { let h = hosted(); (h.height / 20, h.width / 60) };
                let mut h = hosted_with(Some((column * 60, line * 13 + 9 + extra)));
                if name == "image" {
                    h.vm.set_display_host(Some(Box::new(crate::fonts::Display::new().unwrap())));
                    assert!(h.vm.open_display());
                }
                h.eval(&format!("(progn (setq auto-hscroll-mode nil truncate-partial-width-windows nil truncate-lines nil buffer-invisibility-spec t) (mapc #'delete-overlay (overlays-in 1 (point-max))) (erase-buffer) {insert} (goto-char 1) (set-window-start nil 1))"));
                h.paint();
                if name == "image" { assert_eq!(h.eval("(cdr (image-size (get-text-property (1- (search-forward \"pic\")) 'display) t))"), "70"); h.eval("(goto-char 1)"); }
                if extra == 0 { body = h.eval("(window-body-height nil t)").parse().unwrap(); }
                answers.push((1..2600).map(|pos| h.eval(&format!("(and (<= {pos} (point-max)) (pos-visible-in-window-p {pos} nil t))"))).collect());
            }
            let place = |answer: &str| -> Option<(i64, i64)> {
                let mut fields = answer.trim_matches(['(', ')']).split(' ').map(|n| n.parse::<i64>().ok());
                Some((fields.next()??, fields.next()??))
            };
            let (tall, mut cut) = (&answers[1], 0);
            for (pos, (short, tall)) in answers[0].iter().zip(tall).enumerate().map(|(i, p)| (i + 1, p)) {
                match (place(short), place(tall)) {
                    (Some(s), t) => {
                        if Some(s) != t { wrong.push(format!("{name}: {pos}: {short}, taller {tall}")); }
                        cut += usize::from(short.split(' ').count() > 2);
                    }
                    (None, Some((_, y))) if y < body => wrong.push(format!("{name}: {pos}: not shown at {y} of {body}: {tall}")),
                    (None, Some(_)) => {}
                    (None, None) => {}
                }
            }
            if cut == 0 { wrong.push(format!("{name}: no position is in the cut row")); }
        }
        assert!(wrong.is_empty(), "{}", wrong.iter().take(40).cloned().collect::<Vec<_>>().join("\n"));
    }

    /// A line longer than a measurement's batch is measured in parts, but
    /// never cut inside a sequence the layout composes into one glyph: a
    /// flag across the cut measures as the one glyph it paints.
    #[test]
    fn a_long_line_is_never_measured_apart_inside_a_composed_glyph() {
        let mut h = hosted();
        let width = |h: &mut Hosted, text: &str| h.eval(&format!(
            "(progn (setq truncate-lines t) (erase-buffer) (insert {text}) (car (window-text-pixel-size nil 1 nil 100000000)))"))
            .parse::<i64>().unwrap();
        // A flag; and a man, ZWJ and an indicator that compose, then a flag
        // of the next two, which the layout pairs past the first's run.
        for (n, composed) in [(16384, "\"\u{1F1EC}\u{1F1F7}\""), (16381, "\"\u{1F468}\u{200D}\u{1F1E6}\u{1F1EC}\u{1F1E7}\"")] {
            let long = format!("(make-string {n} ?a)");
            let (alone, cluster) = (width(&mut h, &long), width(&mut h, composed));
            // The batches of the line after "x\n" put their cut inside it.
            for lead in ["\"x\\n\"", "\"\""] {
                assert_eq!(width(&mut h, &format!("{lead} {long} {composed} \"\\n\"")), alone + cluster, "{n} after {lead}");
            }
        }
    }

    /// With the pane gap's bottom divider and internal border
    /// (VM2-PANE-CHROME), moving point down a line at a time keeps the
    /// cursor on a whole row above the mode line: the visibility check lays
    /// the window out at the height the painted snapshot has, its bottom
    /// divider excluded, and so scrolls when the painted window does.
    #[test]
    fn point_below_a_window_with_a_bottom_divider_scrolls_it() {
        let mut h = hosted();
        h.vm.set_display_host(Some(Box::new(crate::fonts::Display::new().unwrap())));
        assert!(h.vm.open_display());
        // A body 3 pixels short of 20 whole rows: with its 6-pixel divider
        // counted, it would seem to hold 20.
        let [line, column] = ["(frame-char-height)", "(frame-char-width)"].map(|form| h.eval(form).parse::<u32>().unwrap());
        h.height = 22 * line + 15;
        h.vm.set_frame_geometry(h.width, h.height, line, column).unwrap();
        h.eval(r#"(progn (modify-frame-parameters nil '((bottom-divider-width . 6) (internal-border-width . 6)))
          (erase-buffer) (let ((i 0)) (while (< i 100) (insert (format "line %d\n" i)) (setq i (1+ i))))
          (goto-char 1) (set-window-start nil 1))"#);
        assert_eq!(h.eval("(list (window-bottom-divider-width) (- (window-body-height nil t) (* 20 (frame-char-height))))"), "(6 -3)");
        h.paint();
        let mut scrolled = false;
        for step in 0..30 {
            h.eval("(forward-line 1)");
            let paint = h.paint();
            let band = paint.glyphs.iter().find(|g| g.5 == GlyphRowRole::ModeLine).map(|g| g.2).unwrap();
            let (_, y, _, height) = paint.cursor.unwrap_or_else(|| panic!("step {step}: no cursor on a whole row"));
            assert!(y + height <= band, "step {step}: cursor at {y}+{height} past the mode line at {band}");
            scrolled |= h.eval("(window-start)") != "1";
        }
        assert!(scrolled, "the window scrolled");
    }

    /// A default face shrunk live, with no frame resize, makes rows shorter
    /// than the frame's line: the window still fills with text, and point
    /// moved below its last whole row still scrolls it, the text it has
    /// not shown being no end of the buffer.
    #[test]
    fn a_shrunk_default_face_fills_and_scrolls_the_window() {
        let mut h = hosted();
        h.eval(r#"(progn (erase-buffer)
          (let ((i 0)) (while (< i 300) (insert (format "line %d\n" i)) (setq i (1+ i))))
          (goto-char 1) (set-window-start nil 1))"#);
        h.paint();
        h.eval("(internal-set-lisp-face-attribute 'default :height 60 (selected-frame))");
        let paint = h.paint();
        let band = paint.glyphs.iter().find(|g| g.5 == GlyphRowRole::ModeLine).map(|g| g.2).unwrap();
        let text = || paint.glyphs.iter().filter(|g| g.5 == GlyphRowRole::Text);
        let row = text().map(|g| g.4).fold(f32::MAX, f32::min);
        let bottom = text().map(|g| g.2 + g.4).fold(0.0, f32::max);
        assert!(row < h.eval("(frame-char-height)").parse::<f32>().unwrap(), "rows of {row}px are shorter than the frame's line");
        assert!(bottom + row > band, "text fills the window: its last row ends at {bottom}, the band starts at {band}");
        // Down a line at a time: the start moves once point passes the last whole row.
        let mut scrolled = false;
        for step in 0..((band / row) as usize + 5) {
            h.eval("(forward-line 1)");
            let paint = h.paint();
            let (_, y, _, height) = paint.cursor.unwrap_or_else(|| panic!("step {step}: no cursor on a whole row"));
            assert!(y + height <= band, "step {step}: cursor at {y}+{height} past {band}");
            scrolled |= h.eval("(window-start)") != "1";
        }
        assert!(scrolled, "the window scrolled");
    }

    /// A mode line enabled while point is on the window's bottom whole row
    /// takes that row: redisplay scrolls so point shows above the band, as
    /// pinned GNU does (start 1 -> 8 at its geometry). Removing the band, or
    /// adding a header line, which Romacs does not paint, keeps the cursor
    /// on a whole row.
    #[test]
    fn a_mode_line_enabled_over_points_row_scrolls_the_window() {
        let mut h = hosted();
        h.eval(r#"(progn (setq mode-line-format nil) (erase-buffer)
          (let ((i 0)) (while (< i 100) (insert (format "line %d\n" i)) (setq i (1+ i))))
          (goto-char 1) (set-window-start nil 1))"#);
        h.paint();
        // Point to the last whole row.
        h.eval("(while (let ((v (pos-visible-in-window-p (line-beginning-position 2) nil t))) (and v (= (length v) 2))) (forward-line 1))");
        let paint = h.paint();
        assert_eq!(h.eval("(window-start)"), "1", "point on the bottom whole row keeps the start");
        let (_, y, _, height) = paint.cursor.expect("cursor on the bottom row");
        assert!(y + height <= paint.window_height as f32 && y + 2.0 * height > paint.window_height as f32, "point is on the bottom row: {y}+{height}");
        let cursor_in_text = |h: &mut Hosted, what: &str| {
            let paint = h.paint();
            let bottom = paint.glyphs.iter().find(|g| g.5 == GlyphRowRole::ModeLine).map_or(paint.window_height as f32, |g| g.2);
            let (_, y, _, height) = paint.cursor.unwrap_or_else(|| panic!("{what}: the cursor is clipped"));
            assert!(y + height <= bottom, "{what}: cursor at {y}+{height} past {bottom}");
        };
        h.eval("(setq mode-line-format '(\"%b\"))");
        cursor_in_text(&mut h, "mode line enabled");
        assert_eq!(h.eval("(window-start)"), "8", "the band took point's row: the window scrolls as GNU does");
        h.eval("(setq mode-line-format nil)");
        cursor_in_text(&mut h, "mode line removed");
        h.eval("(setq header-line-format \"header\")");
        cursor_in_text(&mut h, "header line set");
        h.eval("(setq mode-line-format '(\"%b\"))");
        cursor_in_text(&mut h, "mode line again, with a header line");
    }

    /// A window that starts on a continuation row: the host's glyphs and
    /// the VM's answers agree there, TABs stopping as from the line start.
    #[test]
    fn a_window_starting_on_a_continuation_row_agrees() {
        let mut h = hosted();
        // 29 columns before the `\'; the second row starts at 30.
        h.eval("(progn (setq truncate-partial-width-windows nil) (erase-buffer) (insert (make-string 34 ?a) \"\\tz\\nnext\") (goto-char 36) (set-window-start nil 30))");
        let paint = h.paint();
        let z = paint.glyphs.iter().find(|g| g.0 == 'z').unwrap();
        let first = paint.glyphs.iter().filter(|g| g.5 == GlyphRowRole::Text && g.0 != '\\').map(|g| g.2).fold(f32::MAX, f32::min);
        assert_eq!((h.eval("(window-start)").as_str(), first), ("30", 0.0), "starts on the continuation row");
        assert_eq!(h.eval("(pos-visible-in-window-p 36 nil t)"), format!("({} {})", z.1 as i64, z.2 as i64));
        assert_eq!(h.eval("(car (nth 2 (posn-at-point 36)))"), (z.1 as i64).to_string());
        // From the line start z stands past a TAB stop counted over both rows.
        assert_eq!(z.1 as i64, 110);
    }

    /// Redisplay fontifies the rows a window shows as the host continues
    /// them: lines several screen rows long fill the window before as many
    /// logical lines as it has rows, and those past its end stay unfontified.
    #[test]
    fn redisplay_fontifies_the_screen_rows_a_window_shows() {
        let mut h = hosted();
        h.eval(r#"(progn (setq truncate-partial-width-windows nil) (erase-buffer)
          (let ((i 0)) (while (< i 40) (insert (make-string 200 ?x) "\n") (setq i (1+ i))))
          (goto-char 1) (set-window-start nil 1)
          (setq hosted-fontified nil)
          (setq fontification-functions
                (list (lambda (pos)
                        (setq hosted-fontified (cons pos hosted-fontified))
                        (put-text-property pos (save-excursion (goto-char pos) (forward-line 1) (point)) 'fontified t)))))"#);
        h.paint();
        let called = h.eval("(reverse hosted-fontified)");
        let shown = h.eval("(let ((p 1) starts) (while (< p (window-end)) (setq starts (cons p starts) p (+ p 201))) (reverse starts))");
        assert_eq!(called, shown, "fontified line starts against the window's end");
        let rows = h.eval("(window-body-height)").parse::<usize>().unwrap();
        assert!(called.split(' ').count() < rows, "{called}: fewer lines than the window's {rows} rows");
    }

    /// Fontification that swaps a tall face for a small one shows more of a
    /// continued line than the walk measured with the tall face, so
    /// redisplay fontifies what comes into view, for as many passes as that
    /// takes: every position it paints is fontified.
    #[test]
    fn redisplay_fontifies_what_a_shrinking_face_brings_into_view() {
        let mut h = hosted();
        for chunk in [300, 50] {
            h.eval(&format!(r#"(progn (setq truncate-partial-width-windows nil) (erase-buffer)
              (insert (propertize (make-string 3000 ?x) 'face 'hosted-big))
              (goto-char 1) (set-window-start nil 1)
              (setq fontification-functions
                    (list (lambda (pos)
                            (let ((end (min (point-max) (+ pos {chunk}))))
                              (remove-text-properties pos end '(face nil))
                              (put-text-property pos end 'fontified t))))))"#));
            h.paint();
            let end = h.eval("(window-end)").parse::<i64>().unwrap();
            // Past 300 characters: six 50-character chunks, more passes
            // than the retry bound.
            assert!(end > 301, "{chunk}: the window shows past 300 characters: {end}");
            assert_eq!(h.eval("(text-property-not-all 1 (window-end) 'fontified t)"), "nil", "{chunk}: unfontified text before the window end {end}");
        }
    }

    /// A function that shrinks faces but never sets `fontified': redisplay
    /// walks only the text each pass brings into view, so it calls the
    /// function at ever later positions and stops once the view stops
    /// growing.
    #[test]
    fn redisplay_stops_when_a_shrinking_fontifier_never_fontifies() {
        let mut h = hosted();
        h.eval(r#"(progn (setq truncate-partial-width-windows nil) (erase-buffer)
          (insert (propertize (make-string 3000 ?x) 'face 'hosted-big))
          (goto-char 1) (set-window-start nil 1)
          (setq hosted-calls nil)
          (setq fontification-functions
                (list (lambda (pos)
                        (setq hosted-calls (cons pos hosted-calls))
                        (remove-text-properties pos (min (point-max) (+ pos 50)) '(face nil))))))"#);
        h.paint();
        let calls = h.eval("(reverse hosted-calls)");
        let calls: Vec<i64> = calls.trim_matches(['(', ')']).split(' ').map(|n| n.parse().unwrap()).collect();
        assert!(calls.len() > 1, "{calls:?}: a pass for the text the first one brought into view");
        assert!(calls.windows(2).all(|w| w[0] < w[1]), "{calls:?}: each pass walks only text newly in view");
    }

    /// A window fontified ahead of its layout, through where its last
    /// layout from the same start ended, shows text past that once its
    /// faces shrink: redisplay walks on from there, not again from the
    /// start, so a function that never sets `fontified` is called at ever
    /// later positions.
    #[test]
    fn redisplay_walks_on_from_what_it_fontified_ahead() {
        let mut h = hosted();
        h.eval(r"(progn (setq truncate-partial-width-windows nil) (erase-buffer)
          (insert (propertize (make-string 3000 ?x) 'face 'hosted-big))
          (goto-char 1) (set-window-start nil 1))");
        h.paint();
        h.eval(r"(progn (put-text-property 1 (point-max) 'fontified nil)
          (setq hosted-calls nil)
          (setq fontification-functions
                (list (lambda (pos)
                        (setq hosted-calls (cons pos hosted-calls))
                        (remove-text-properties pos (min (point-max) (+ pos 1000)) '(face nil))))))");
        h.paint();
        let calls = h.eval("(reverse hosted-calls)");
        let calls: Vec<i64> = calls.trim_matches(['(', ')']).split(' ').map(|n| n.parse().unwrap()).collect();
        assert!(calls.len() > 1, "{calls:?}: a pass for the text past what was fontified ahead");
        assert!(calls.windows(2).all(|w| w[0] < w[1]), "{calls:?}: no text is walked twice");
    }

    /// A window fontified ahead of its layout through where its last layout
    /// ended, which a character typed before it leaves inside a multibyte
    /// character: that end is taken at the character's start, and
    /// redisplay goes on.
    #[test]
    fn fontifying_ahead_takes_a_stale_end_at_a_character() {
        let mut h = hosted();
        h.eval(r"(progn (erase-buffer) (insert (make-string 3000 ?α)) (goto-char 1) (set-window-start nil 1)
          (setq fontification-functions (list (lambda (pos) (put-text-property pos (min (point-max) (+ pos 100)) 'fontified t)))))");
        h.paint();
        h.eval(r"(progn (goto-char 1) (insert ?a) (put-text-property 1 (point-max) 'fontified nil))");
        h.paint();
        assert_eq!(h.eval("(get-text-property 1 'fontified)"), "t");
    }

    /// A function that, fontifying ahead of a layout, shows another buffer
    /// in the window: that buffer is walked from the window's start, not
    /// from where the first buffer's walk ended.
    #[test]
    fn a_buffer_shown_while_fontifying_ahead_is_walked_from_its_start() {
        let mut h = hosted();
        h.eval(r#"(progn (erase-buffer) (insert (make-string 3000 ?x)) (goto-char 1) (set-window-start nil 1)
          (with-current-buffer (get-buffer-create "other") (insert (make-string 3000 ?y)))
          (set-default 'fontification-functions (list (lambda (pos) (put-text-property pos (min (point-max) (+ pos 100)) 'fontified t)))))"#);
        h.paint();
        h.eval(r#"(progn (put-text-property 1 (point-max) 'fontified nil)
          (setq hosted-calls nil)
          (set-default 'fontification-functions
            (list (lambda (pos)
                    (push (cons (buffer-name) pos) hosted-calls)
                    (if (equal (buffer-name) "other")
                        (put-text-property pos (min (point-max) (+ pos 100)) 'fontified t)
                      (set-window-buffer (selected-window) "other" t)
                      (set-window-start (selected-window) 1 t))))))"#);
        h.paint();
        let calls = h.eval("(reverse hosted-calls)");
        assert!(calls.contains(r#"("other" . 1)"#), "{calls}");
    }

    /// A function that, fontifying ahead of a layout, inserts text before
    /// what that walk fontified: the range shown is walked again from the
    /// start, so the new text is fontified.
    #[test]
    fn text_inserted_while_fontifying_ahead_is_fontified() {
        let mut h = hosted();
        h.eval(r"(progn (erase-buffer) (insert (make-string 3000 ?x)) (goto-char 1) (set-window-start nil 1)
          (setq fontification-functions (list (lambda (pos) (put-text-property pos (min (point-max) (+ pos 100)) 'fontified t)))))");
        h.paint();
        h.eval(r#"(progn (put-text-property 1 (point-max) 'fontified nil)
          (setq hosted-inserted nil)
          (setq fontification-functions
            (list (lambda (pos)
                    (put-text-property pos (min (point-max) (+ pos 100)) 'fontified t)
                    (unless hosted-inserted
                      (setq hosted-inserted t)
                      (save-excursion (goto-char 1) (insert "zz")))))))"#);
        h.paint();
        assert_eq!(h.eval("(get-text-property 1 'fontified)"), "t");
    }

    /// A collection while fontifying ahead of a layout: redisplay goes on
    /// from the window's traced copy, wherever the collection moved it.
    #[test]
    fn a_collection_while_fontifying_ahead_leaves_the_window_current() {
        let mut h = hosted();
        h.eval(r"(progn (erase-buffer) (insert (make-string 3000 ?x)) (goto-char 1) (set-window-start nil 1)
          (setq fontification-functions (list (lambda (pos) (put-text-property pos (min (point-max) (+ pos 100)) 'fontified t)))))");
        h.paint();
        h.eval(r"(progn (put-text-property 1 (point-max) 'fontified nil)
          (setq fontification-functions
            (list (lambda (pos)
                    (dotimes (_ 2000) (make-string 16 ?g))
                    (garbage-collect)
                    (put-text-property pos (min (point-max) (+ pos 100)) 'fontified t)))))");
        h.paint();
        assert_eq!(h.eval("(get-text-property 1 'fontified)"), "t");
    }

    /// A row a plain newline starts measures alone, whatever the line
    /// before holds: gnosis's review centres each line with an overlay
    /// string, then measures the next line.  The line holding the string
    /// measures as the host paints it: the space, aligned past the window's
    /// edge, stretches to a pixel short of the continuation glyph, and its
    /// text continues on the next row, where pinned GNU's measure starts
    /// (move_it_by_lines 0 to the screen line showing FROM; harness/wtps_live.py
    /// `own-row-before-string').
    #[test]
    fn a_row_after_a_plain_newline_measures_without_the_line_before() {
        let mut h = hosted();
        h.eval(r#"(progn (erase-buffer) (insert "first line\nwhich fuse") (goto-char 1) (set-window-start nil 1))"#);
        let plain = h.eval("(window-text-pixel-size nil 12 22 1000)");
        h.eval(r#"(overlay-put (make-overlay 1 11) 'before-string (propertize " " 'display '(space :align-to 30)))"#);
        assert_eq!(h.eval("(window-text-pixel-size nil 12 22 1000)"), plain);
        h.eval("(setq truncate-partial-width-windows nil)");
        let paint = h.paint();
        let column = h.eval("(frame-char-width)").parse::<f32>().unwrap();
        let first: Vec<_> = paint.glyphs.iter().filter(|g| g.5 == GlyphRowRole::Text && g.2 == 0.0).collect();
        assert_eq!((first[0].0, first[0].1, first[0].1 + first[0].3), ('\t', 0.0, paint.window_width as f32 - first.last().unwrap().3 - 1.0),
                   "the space stretches to a pixel short of the continuation glyph, column {column}");
    }

    /// `window-end' with UPDATE lays the window out from its start as
    /// Fwindow_end (window.c:1782) does: the end the host's paint then
    /// records, asked before that paint catches up with the edit.
    #[test]
    fn window_end_update_answers_the_end_the_host_paints() {
        let mut h = hosted();
        for insert in [
            r#"(dotimes (i 40) (insert (format "line %d\n" i)))"#,
            r#"(insert "short\nno newline")"#,
            r#"(insert "short\n")"#,
            r#"(insert "")"#,
            r#"(dotimes (i 18) (insert "x\n")) (insert (propertize "BIG\n" 'face 'hosted-big) "after\nmore\n")"#,
            r#"(dotimes (i 40) (insert (format "line %d\n" i))) (narrow-to-region 20 60)"#,
        ] {
            h.eval(&format!("(progn (widen) (erase-buffer) {insert} (goto-char (point-min)) (set-window-start nil (point-min)))"));
            let update = h.eval("(window-end nil t)");
            h.paint();
            assert_eq!(update, h.eval("(window-end)"), "{insert}");
        }
        h.eval("(widen)");
    }

    /// A header line's `(space ...)' displays land where pinned GNU X11's
    /// do (tests/header_line_stretch.el and .gnu): its text from the
    /// window's left edge, over the fringe; an `:align-to' target, columns,
    /// pixels or a window element, counted from the text area's left edge,
    /// a left margin included; a `:width' in pixels; a target the text
    /// passed, no room. tabulated-list.el's columns land over its rows'.
    #[test]
    fn header_line_stretches_land_where_gnus_do() {
        // GNU's frame: 1216 by 876 pixels.
        let mut h = hosted_with(Some((1216, 876)));
        let probes: Vec<&str> = include_str!("../tests/header_line_stretch.el").lines()
            .filter(|l| !l.is_empty() && !l.starts_with(';')).collect();
        let gnu: Vec<&str> = include_str!("../tests/header_line_stretch.gnu").lines().filter(|l| !l.starts_with(';')).collect();
        assert_eq!(probes.len(), gnu.len());
        // GNU's metrics: 10-pixel columns and 8-pixel fringes (the rows'
        // height is not compared).
        assert_eq!(gnu[2], "(10 25 (8 8 nil nil))");
        // A window system's frame, whose windows have fringes.
        h.vm.set_display_host(Some(Box::new(crate::fonts::Display::new().unwrap())));
        assert!(h.vm.open_display());
        h.eval("(modify-frame-parameters nil '((left-fringe . 8) (right-fringe . 8)))");
        assert_eq!(h.eval("(list (frame-char-width) (window-fringes))"), "(10 (8 8 nil nil))");
        // posn-at-x-y is GNU's only: the band is read from the paint.
        // One window across the frame, as GNU's.
        h.eval("(delete-other-windows-internal)");
        assert_eq!(h.eval("(window-pixel-width)"), "1216");
        // No GNU faces.el: the header line's face is the default's, no box.
        h.eval("(progn (defun probe-header (_) nil) (unless (fboundp (quote posn-x-y)) (defun posn-x-y (position) (nth 2 position))))");
        // Each GNU entry `("C" X)': its character and x, but a stretch's
        // (` '), which paints no glyph here.
        let glyphs_of = |answer: &str| -> Vec<(char, i64)> {
            answer.split("(\"").skip(1).filter_map(|entry| {
                let (ch, rest) = entry.split_once("\" ")?;
                let x = rest.split(')').next()?.parse().ok()?;
                Some((ch.chars().next()?, x)).filter(|(c, _)| *c != ' ')
            }).collect()
        };
        for (index, probe) in probes.iter().enumerate() {
            // The real tabulated-list.el needs GNU's Lisp; its explicit twin follows it.
            if index < 3 || probe.contains("(tabulated-list-mode)") { continue; }
            let answer = h.eval(probe);
            let painted: Vec<(char, i64)> = h.paint().glyphs.iter().filter(|g| g.5 == GlyphRowRole::HeaderLine)
                .map(|g| (g.0, g.1 as i64)).collect();
            assert_eq!(painted, glyphs_of(gnu[index]), "{probe}");
            // A tabulated list's rows: their columns, which posn-at-point
            // gives from the text area as GNU's does.
            if gnu[index].starts_with("(((") {
                let rows = &gnu[index][gnu[index].rfind('(').unwrap()..gnu[index].len() - 1];
                assert_eq!(answer, format!("(nil {rows})"), "{probe}");
            }
        }
    }

    /// A header line paints above the text, and pos-visible-in-window-p
    /// counts from the window's top as GNU's does (window_top_y), and
    /// posn-at-point from the text area: the text starts below the band,
    /// whose height the body loses.
    #[test]
    fn a_header_line_paints_above_the_text_and_shrinks_the_body() {
        let mut h = hosted();
        h.eval(r#"(progn (erase-buffer) (dotimes (i 40) (insert (format "line %d\n" i)))
                         (setq header-line-format "Header") (goto-char 1) (set-window-start nil 1))"#);
        let update = h.eval("(window-end nil t)");
        let paint = h.paint();
        let header: String = paint.glyphs.iter().filter(|g| g.5 == GlyphRowRole::HeaderLine).map(|g| g.0).collect();
        assert_eq!(header, "Header");
        let band = paint.glyphs.iter().find(|g| g.5 == GlyphRowRole::HeaderLine).map(|g| (g.2, g.4)).unwrap();
        let first = paint.glyphs.iter().find(|g| g.5 == GlyphRowRole::Text).unwrap();
        assert_eq!((band.0, first.0, first.2), (0.0, 'l', band.1), "the text starts below the band");
        let mode_y = paint.glyphs.iter().find(|g| g.5 == GlyphRowRole::ModeLine).map(|g| g.2).unwrap();
        let body = (mode_y - band.1) as i64;
        assert_eq!(h.eval("(list (window-header-line-height) (window-body-height nil t))"), format!("({} {body})", band.1 as i64));
        assert_eq!(h.eval("(pos-visible-in-window-p 1 nil t)"), format!("(0 {})", band.1 as i64));
        // posn-at-point's (X . Y) counts from the text area (harness/wtps_live.py `tabulated-list').
        assert_eq!(h.eval("(nth 2 (posn-at-point 1))"), "(0 . 0)");
        assert_eq!(update, h.eval("(window-end)"));
        h.eval("(setq header-line-format nil)");
    }

    /// `recenter' and `scroll-up' move by the host's screen lines:
    /// M->'s `(recenter -3)' paints point three lines up from the bottom
    /// row, and `scroll-up' paints from the start it set, keeping
    /// `next-screen-context-lines' of the old page.
    #[test]
    fn recenter_and_scroll_up_set_the_start_the_host_paints() {
        let mut h = hosted();
        h.eval(r#"(progn (erase-buffer) (dotimes (i 100) (insert (format "line %d\n" i))) (goto-char (point-max)) (recenter -3))"#);
        let paint = h.paint();
        let line = h.eval("(frame-char-height)").parse::<f32>().unwrap();
        let rows = h.eval("(window-body-height)").parse::<f32>().unwrap();
        let cursor = paint.cursor.expect("cursor");
        assert_eq!(cursor.1, (rows - 3.0) * line, "point on the third row from the bottom");
        let first: String = paint.glyphs.iter().filter(|g| g.5 == GlyphRowRole::Text).take_while(|g| g.2 == 0.0).map(|g| g.0).collect();
        let start = h.eval("(save-excursion (goto-char (window-start)) (buffer-substring-no-properties (point) (line-end-position)))");
        assert_eq!(format!("{first:?}"), start);
        h.eval("(progn (goto-char 1) (set-window-start nil 1) (scroll-up))");
        let paint = h.paint();
        let first: String = paint.glyphs.iter().filter(|g| g.5 == GlyphRowRole::Text).take_while(|g| g.2 == 0.0).map(|g| g.0).collect();
        let expected = h.eval("(format \"line %d\" (- (window-body-height) next-screen-context-lines))");
        assert_eq!(format!("{first:?}"), expected, "scroll-up keeps the old page's last lines");
    }

    /// `recenter` in a window not painted in the current faces (an agent
    /// chat shown in a reused window) chooses from the rows the
    /// coming paint lays out, as in a window painted now: over rows of
    /// mixed heights, for each form of its argument, both start alike, the
    /// paint keeps that start and shows point's row whole. A point row too
    /// tall for the rows that must fit below it keeps the start, as GNU.
    #[test]
    fn recentring_a_window_not_painted_in_these_faces_uses_the_rows_it_paints() {
        let mut h = hosted();
        let text = r#"(progn (defface rp-big '((t :height 1.8)) "") (defvar rp-n 0) (erase-buffer)
            (dotimes (i 120) (insert (if (= (% i 7) 0) (propertize (format "%03d heading\n" i) 'face 'rp-big)
                                       (format "%03d line %s\n" i (make-string (* 13 (% i 9)) ?x))))))"#;
        h.eval(text);
        // A new face: what faces realize may change, and no window is painted in them.
        let flip = "(eval (list 'defface (intern (format \"rp-flip-%d\" (setq rp-n (1+ rp-n)))) ''((t :foreground \"red\")) \"\"))";
        for (point, arg) in [("(point-max)", "-1"), ("(point-max)", "nil"), ("2000", "-3"), ("2000", "3"), ("2000", "0"), ("2000", "'(4)"), ("1500", "-1")] {
            let recentred = format!("(progn (goto-char {point}) (recenter {arg}) (window-start))");
            h.eval("(progn (set-window-start nil 1) (goto-char 1))");
            h.paint();
            let painted = h.eval(&recentred);
            h.eval("(progn (set-window-start nil 1) (goto-char 1))");
            h.paint();
            h.eval(flip);
            let refaced = h.eval(&recentred);
            assert_eq!(refaced, painted, "{point} {arg}: the rows before a paint are the paint's");
            h.paint();
            assert_eq!(h.eval("(window-start)"), refaced, "{point} {arg}: the paint keeps the start");
            assert_eq!(h.eval("(length (pos-visible-in-window-p (point) nil t))"), "2", "{point} {arg}: point's row whole");
        }
        // Two lines tall, point on a heading 1.8 lines tall: the rows below it
        // do not fit, and the start stays.
        let (line, column) = (h.eval("(frame-char-height)").parse::<u32>().unwrap(), h.eval("(frame-char-width)").parse::<u32>().unwrap());
        let lines = 2 + h.eval("(- (window-total-height) (window-body-height))").parse::<u32>().unwrap() + h.eval("(window-total-height (minibuffer-window))").parse::<u32>().unwrap();
        let mut small = hosted_with(Some((column * 60, line * lines)));
        small.eval(text);
        small.paint();
        small.eval(flip);
        assert_eq!(small.eval("(progn (goto-char (point-min)) (search-forward \"070 heading\") (let ((start (window-start))) (recenter -2) (list (eq start (window-start)) (window-body-height))))"), "(t 2)");
    }

    /// The display elements GNU's iterator delivers, as the host paints
    /// them: each row's glyphs and stretches, and the VM's answers over
    /// them. ROWS is each painted row's text, a stretch as a TAB; each
    /// logical line is one row, measured to its newline, and where the host
    /// shows the cursor for a position, pos-visible-in-window-p and
    /// posn-at-point answer its place and glyph.
    /// The mini-window keeps room at a row's end for its continuation
    /// glyph as the host advances it: `ɛ' is one column by its Unicode
    /// width but two in the pinned dual-width Japanese fixture font, so 59
    /// columns take two rows of 58.
    #[test]
    fn the_mini_window_reserves_its_continuation_glyphs_advance() {
        assert!(romacs_font::register_font_file(romacs_test_fonts::plemol_jp_console_nf_regular()));
        let mut h = hosted_in(None, Some("PlemolJP Console NF"));
        h.eval("(progn (put 'display-table 'char-table-extra-slots 18) (setq resize-mini-windows t)
          (with-current-buffer (window-buffer (minibuffer-window))
            (erase-buffer) (insert (make-string 59 ?y))))");
        h.paint();
        let line = h.eval("(frame-char-height)").parse::<i64>().unwrap();
        assert_eq!(h.eval("(window-pixel-height (minibuffer-window))"), line.to_string(), "59 columns beside `\\'");
        h.eval("(with-current-buffer (window-buffer (minibuffer-window))
          (setq buffer-display-table (make-char-table 'display-table)) (set-char-table-extra-slot buffer-display-table 1 ?ɛ))");
        h.paint();
        assert_eq!(h.eval("(window-pixel-height (minibuffer-window))"), (2 * line).to_string(), "a two-column `ɛ' leaves 58");
    }

    /// Under `word-wrap' an element is whitespace by the text under it
    /// (IT_DISPLAYING_WHITESPACE): a space over a letter is no wrap point,
    /// a letter over a space is one. The host breaks the rows where the
    /// motion does, so every position shows where the VM places it.
    #[test]
    fn word_wrap_classes_elements_by_the_text_under_them() {
        let mut h = hosted();
        let (d, b) = ("d".repeat(25), "b".repeat(25));
        for (insert, rows) in [
            (r#"(insert "abc" (propertize "X" 'display '(space :width 1)) (make-string 30 ?d) " tail")"#, vec![format!("abc\t{d}\\"), "ddddd tail".to_owned()]),
            (r#"(insert (make-string 10 ?a) (propertize " " 'display "Y") (make-string 25 ?b) " tail")"#, vec!["aaaaaaaaaaY\\".to_owned(), format!("{b} \\"), "tail".to_owned()]),
        ] {
            h.eval(&format!("(progn (erase-buffer) (kill-all-local-variables) (setq truncate-partial-width-windows nil word-wrap t) {insert} (goto-char 1) (set-window-start nil 1))"));
            let paint = h.paint();
            let mut text: Vec<_> = paint.glyphs.iter().filter(|g| g.5 == GlyphRowRole::Text).copied().collect();
            text.sort_by(|a, b| (a.2, a.1).partial_cmp(&(b.2, b.1)).unwrap());
            let mut painted = vec![String::new(); paint.rows.len()];
            for g in &text { painted[paint.rows.iter().position(|r| r.y == g.2).unwrap()].push(g.0); }
            assert_eq!(painted.iter().filter(|r| !r.is_empty()).collect::<Vec<_>>(), rows.iter().collect::<Vec<_>>(), "{insert}: painted rows");
            let last = h.eval("(point-max)").parse::<usize>().unwrap();
            for pos in 1..=last {
                h.eval(&format!("(goto-char {pos})"));
                let Some((x, y, _, _)) = h.paint().cursor else { continue };
                assert_eq!(h.eval(&format!("(pos-visible-in-window-p {pos} nil t)")), format!("({} {})", x as i64, y as i64), "{insert}: visible {pos}");
            }
        }
    }

    fn agree_painted(h: &mut Hosted, insert: &str, rows: &[&str]) {
        // GNU's kill-all-local-variables resets the invisibility spec
        // (buffer.c:1163); Romacs's keeps the last case's.
        h.eval(&format!("(progn (erase-buffer) (delete-all-overlays) (kill-all-local-variables) (setq buffer-invisibility-spec t truncate-partial-width-windows nil) {insert} (goto-char 1) (set-window-start nil 1))"));
        let paint = h.paint();
        // A row as it shows, its line number's gutter first.
        let mut text: Vec<_> = paint.glyphs.iter().filter(|g| g.5.is_text_row()).copied().collect();
        text.sort_by(|a, b| (a.2, a.1).partial_cmp(&(b.2, b.1)).unwrap());
        let row_of = |y: f32| paint.rows.iter().position(|r| r.y == y).unwrap();
        let mut painted = vec![String::new(); paint.rows.len()];
        let mut right = vec![0.0f32; paint.rows.len()];
        for g in &text {
            painted[row_of(g.2)].push(g.0);
            right[row_of(g.2)] = right[row_of(g.2)].max(g.1 + g.3);
        }
        assert_eq!(painted, rows, "{insert}: painted rows");
        let last = h.eval("(point-max)").parse::<usize>().unwrap();
        let line_ends: Vec<usize> = h.eval("(let (ends) (save-excursion (goto-char 1) (while (search-forward \"\\n\" nil t) (push (1- (point)) ends))) (nreverse ends))")
            .trim_matches(['(', ')']).split(' ').filter(|n| !n.is_empty() && *n != "nil").map(|n| n.parse().unwrap()).collect();
        let mut start = 1;
        for (row, &end) in line_ends.iter().chain([last].iter()).enumerate() {
            let size = cons(right[row], paint.rows[row].height);
            if end > start { assert_eq!(h.eval(&format!("(window-text-pixel-size nil {start} {end})")), size, "{insert}: line {row}"); }
            start = end + 1;
        }
        let whole = cons(right.iter().copied().fold(0.0, f32::max), paint.rows.iter().map(|r| r.height).sum());
        assert_eq!(h.eval(&format!("(window-text-pixel-size nil nil {last})")), whole, "{insert}: whole");
        assert_eq!(h.eval("(buffer-text-pixel-size)"), whole, "{insert}: buffer");
        for pos in 1..=last {
            h.eval(&format!("(goto-char {pos})"));
            let Some((x, y, width, height)) = h.paint().cursor else { continue };
            let visible = h.eval(&format!("(pos-visible-in-window-p {pos} nil t)"));
            // Around an ellipsis pos_visible_p answers where the text before
            // it ends, not where the cursor shows (harness/wtps_live.py
            // `ellipsis').
            if h.eval(&format!("(and (or (invisible-p {pos}) (invisible-p (max 1 (1- {pos})))) t)")) == "t" { continue; }
            assert_eq!(visible, format!("({} {})", x as i64, y as i64), "{insert}: visible {pos}");
            let posn = h.eval(&format!("(let ((p (posn-at-point {pos}))) (list (nth 2 p) (nth 9 p)))"));
            // Its size is the painted cursor's (GNU: the glyph's).
            assert_eq!(posn, format!("({} {})", cons(x, y), cons(width, height)), "{insert}: posn-at-point {pos}");
        }
    }

    /// `display' strings and spaces, invisible text, overlay strings and
    /// faces, face lists: the host paints what GNU's iterator delivers in
    /// the faces GNU merges, and the VM answers from that layout.
    #[test]
    fn display_elements_answer_as_the_host_paints_them() {
        let mut h = hosted();
        for (insert, rows) in [
            (r#"(insert "a" (propertize "b" 'display "DISP") "c\nnext")"#, &["aDISPc", "next"][..]),
            (r#"(insert "ab" (propertize "hid" 'invisible t) "cd\nx")"#, &["abcd", "x"]),
            (r#"(insert "a" (propertize " " 'display '(space :width 3)) "b\nx" (propertize " " 'display '(space :align-to 12)) "y")"#, &["a\tb", "x\ty"]),
            (r#"(insert "abc" (propertize " " 'display '(space :align-to right)) "\nz")"#, &["abc\t", "z"]),
            (r#"(insert (propertize " " 'display '(space :width text)) "\nz")"#, &["\t", "z"]),
            (r#"(insert "abc\ndef") (overlay-put (make-overlay 2 3) 'before-string "BEF") (overlay-put (make-overlay 5 6) 'after-string (propertize "AFT" 'face 'hosted-big))"#, &["aBEFbc", "dAFTef"]),
            (r#"(insert "abc\ndef") (overlay-put (make-overlay 2 3) 'face 'hosted-big)"#, &["abc", "def"]),
            (r#"(insert "a" (propertize "b" 'display (propertize "WIDE" 'face 'hosted-big)) "c")"#, &["aWIDEc"]),
            (r#"(setq buffer-invisibility-spec '((hide . t))) (insert "ab" (propertize "xyz" 'invisible 'hide) "cd")"#, &["ab...cd"]),
            (r#"(insert (propertize " " 'display '(space :width 2) 'face 'hosted-small) " " (propertize "Run" 'face 'hosted-sans) " 1s" (propertize " " 'display '(space :align-to right)))"#, &["\t Run 1s\t"]),
            (r#"(insert (propertize "abc" 'face '(hosted-big bold)) "\n" (propertize "xyz" 'font-lock-face 'hosted-big))"#, &["abc", "xyz"]),
            (r#"(insert "a" (propertize "b" 'display "") "c")"#, &["ac"]),
            (r#"(insert "a" (propertize "bc" 'invisible t) "\nd")"#, &["a", "d"]),
            // Org's table separators: a space as wide as the glyph it covers.
            (r#"(insert "a" (propertize "-" 'display '(space :relative-width 1)) "b" (propertize "W" 'display '(space :relative-width 2) 'face 'hosted-sans) "c")"#, &["a\tb\tc"]),
            // Line numbers start every row, before its TAB stops and
            // alignments; point's line shows its own number.
            (r#"(setq display-line-numbers t) (insert "a\tb\nc" (propertize " " 'display '(space :align-to 6)) "d")"#, &["  1 a\tb", "  2 c\td"]),
            (r#"(setq display-line-numbers 'relative) (insert "one\ntwo\nthree")"#, &["  1 one", "  1 two", "  2 three"]),
        ] { agree_painted(&mut h, insert, rows); }
        // A line after hidden ones shows its own, longer number.
        h.eval(r#"(progn (erase-buffer) (setq buffer-invisibility-spec t display-line-numbers t) (insert "a\n" (propertize (make-string 120 ?\n) 'invisible t) "b") (goto-char 1) (set-window-start nil 1))"#);
        let paint = h.paint();
        let mut glyphs: Vec<_> = paint.glyphs.iter().filter(|g| g.5.is_text_row()).collect();
        glyphs.sort_by(|a, b| (a.2, a.1).partial_cmp(&(b.2, b.1)).unwrap());
        let second: String = glyphs.iter().filter(|g| g.2 > 0.0).map(|g| g.0).collect();
        assert_eq!(second, "122 b");
        let b = glyphs.iter().find(|g| g.0 == 'b').unwrap().1;
        assert_eq!(h.eval("(car (pos-visible-in-window-p (point-max) nil t))"), (b as i64 + 10).to_string());
        // A continued row's gutter is blanks in the line numbers' face.
        h.eval(r#"(progn (erase-buffer) (setq truncate-partial-width-windows nil display-line-numbers t) (insert (make-string 40 ?x)) (goto-char 1) (set-window-start nil 1))"#);
        let paint = h.paint();
        let mut glyphs: Vec<_> = paint.glyphs.iter().filter(|g| g.5.is_text_row()).collect();
        glyphs.sort_by(|a, b| (a.2, a.1).partial_cmp(&(b.2, b.1)).unwrap());
        let second: String = glyphs.iter().filter(|g| g.2 > 0.0).map(|g| g.0).collect();
        assert!(second.starts_with("    x"), "{second:?}");
        // With line numbers, vertical motion moves to the next line's start.
        h.eval(r#"(progn (erase-buffer) (setq display-line-numbers t) (insert "first\nsecond\nthird") (goto-char 3) (set-window-start nil 1))"#);
        h.paint();
        assert_eq!(h.eval("(list (vertical-motion 1) (point) (line-number-display-width) (line-number-display-width 'columns))"), "(1 7 2 4.0)");
        // A row's first text glyph stays on it though it does not fit, a
        // TAB after the line number too; the text after it continues.
        h.eval(r#"(progn (erase-buffer) (setq truncate-partial-width-windows nil word-wrap t tab-width 40) (insert "\tafter\nnext") (goto-char 1) (set-window-start nil 1))"#);
        let paint = h.paint();
        let a = paint.glyphs.iter().find(|g| g.5 == GlyphRowRole::Text && g.0 == 'a').unwrap();
        assert!(a.2 > 0.0, "the text after the TAB continues on the next row");
        assert_eq!(h.eval("(list (progn (goto-char 2) (vertical-motion 0)) (point) (progn (goto-char 1) (vertical-motion 1)) (point) (cdr (nth 2 (posn-at-point 2))))"),
                   format!("(0 2 1 2 {})", a.2 as i64));
        h.eval("(setq display-line-numbers nil word-wrap nil) (kill-local-variable 'tab-width)");
        // The face lists and overlay faces GNU merges size the glyphs.
        h.eval(r#"(progn (erase-buffer) (insert "abc") (goto-char 1))"#);
        let plain = h.eval("(window-text-pixel-size)");
        h.eval("(overlay-put (make-overlay 2 3) 'face 'hosted-big)");
        assert_ne!(h.eval("(window-text-pixel-size)"), plain, "an overlay's face makes its text bigger");
    }

    /// A window publishes the elements its rows show: past lines it hides,
    /// with the strings an overlay ending at its start shows there.
    #[test]
    fn publication_reaches_what_the_rows_show() {
        let mut h = hosted();
        h.eval(r#"(progn (erase-buffer) (setq buffer-invisibility-spec t) (insert (propertize (make-string 100 ?\n) 'invisible t) "VISIBLE\nend") (goto-char 1) (set-window-start nil 1))"#);
        let paint = h.paint();
        let text: String = paint.glyphs.iter().filter(|g| g.5 == GlyphRowRole::Text).map(|g| g.0).collect();
        assert_eq!(text, "VISIBLEend");
        assert_eq!(h.eval("(window-end)"), h.eval("(window-end nil t)"));
        h.eval(r#"(progn (erase-buffer) (insert "old\nnew\nend") (overlay-put (make-overlay 1 5) 'after-string "AFTER") (goto-char 5) (set-window-start nil 5))"#);
        let paint = h.paint();
        let first: String = paint.glyphs.iter().filter(|g| g.5 == GlyphRowRole::Text && g.2 == 0.0).map(|g| g.0).collect();
        assert_eq!(first, "AFTERnew");
        let x = paint.glyphs.iter().find(|g| g.0 == 'n').unwrap().1;
        assert_eq!(h.eval("(car (pos-visible-in-window-p 5 nil t))"), (x as i64).to_string());
        // An empty buffer still shows an overlay's string, before point.
        h.eval(r#"(progn (delete-all-overlays) (erase-buffer) (overlay-put (make-overlay 1 1) 'before-string "BEFORE") (set-window-start nil 1))"#);
        let paint = h.paint();
        let shown: String = paint.glyphs.iter().filter(|g| g.5 == GlyphRowRole::Text).map(|g| g.0).collect();
        assert_eq!(shown, "BEFORE");
        assert_eq!(h.eval("(car (pos-visible-in-window-p 1 nil t))"), (paint.cursor.unwrap().0 as i64).to_string());
        // An overlay string's space is no text point shows on.
        h.eval(r#"(progn (delete-all-overlays) (insert "ab") (overlay-put (make-overlay 1 1) 'before-string (propertize " " 'display '(space :relative-width 2))) (goto-char 1) (set-window-start nil 1))"#);
        let paint = h.paint();
        let a = paint.glyphs.iter().find(|g| g.0 == 'a').unwrap().1;
        assert!(a > 0.0);
        assert_eq!(paint.cursor.unwrap().0, a);
        assert_eq!(h.eval("(car (pos-visible-in-window-p 1 nil t))"), (a as i64).to_string());
        h.eval("(delete-all-overlays)");
    }

    /// The approximations stay within what the window shows: a measure
    /// ending before it starts is empty, a vertically scrolled window's end
    /// answers, a position rows below the text area is not visible, the
    /// recorded end stays within the text, a refusal counts the queried
    /// buffer's mode, and a unibyte buffer measures by its lines.
    #[test]
    fn approximations_stay_within_what_the_window_shows() {
        let mut h = hosted();
        let ok = |h: &mut Hosted, form: &str| h.eval(&format!("(condition-case e {form} (error (list 'error (car (cdr e)))))"));
        h.eval("(progn (erase-buffer) (kill-all-local-variables) (insert \"a\\n\\n\") (setq selective-display t) (set-window-start nil 1))");
        assert!(!ok(&mut h, "(window-text-pixel-size nil (point-max) t)").starts_with("(error"), "FROM after TO");
        h.eval("(progn (erase-buffer) (kill-all-local-variables) (insert (propertize \"x\" 'display '(when (bobp) . \"y\")) (make-string 3000 ?w) \"\\nend\") (goto-char 1) (set-window-start nil 1))");
        h.paint();
        assert_eq!(ok(&mut h, "(pos-visible-in-window-p 2900)"), "nil", "a position right of a truncated line's text area");
        assert_eq!(ok(&mut h, "(window-text-pixel-size nil nil nil 50 30)"), "(50 . 30)", "X-LIMIT and Y-LIMIT bound the answer");
        h.eval("(set (make-local-variable (quote truncate-partial-width-windows)) nil)");
        assert_eq!(ok(&mut h, "(pos-visible-in-window-p 2900)"), "nil", "a position many rows below the text area");
        assert_eq!(ok(&mut h, "(pos-visible-in-window-p 20)"), "t", "a position on the first row");
        assert_eq!(ok(&mut h, "(progn (set-window-vscroll nil 1 t) (prog1 (integerp (window-end nil t)) (set-window-vscroll nil 0 t)))"), "t", "vscroll");
        assert_eq!(ok(&mut h, "(progn (delete-region 100 (point-max)) (let ((end (window-end nil t))) (and (<= (window-start) end) (<= end (point-max)))))"), "t",
                   "the recorded end within the text");
        ok(&mut h, "(with-temp-buffer (pos-visible-in-window-p 2 (selected-window)))");
        h.eval("(progn (erase-buffer) (kill-all-local-variables) (set-buffer-multibyte nil) (insert \"bytes\\nline\") (goto-char 1) (set-window-start nil 1))");
        for form in ["(window-text-pixel-size)", "(window-text-pixel-size nil t t)", "(window-text-pixel-size nil nil t)",
                     "(pos-visible-in-window-p 3)", "(posn-at-point 3)"] {
            let answer = ok(&mut h, form);
            assert!(!answer.starts_with("(error"), "unibyte {form}: {answer}");
        }
        h.eval("(progn (erase-buffer) (set-buffer-multibyte t))");
    }

    /// Over text the iterator refuses (a `(when FORM ...)' display spec)
    /// motion goes to the end past the last line: a line scroll near the end
    /// still advances the start, and the last line ends the motion.
    #[test]
    fn motion_over_refused_text_ends_past_the_last_line() {
        let mut h = hosted();
        h.eval("(progn (erase-buffer) (kill-all-local-variables) (insert \"ab\\ncd\\nlast\") (put-text-property 1 2 'display '(when (bobp) . \"x\")) (goto-char 1) (set-window-start nil 1))");
        assert_eq!(h.eval("(condition-case e (consp (window-text-pixel-size)) (error (car (cdr e))))"), "t");
        assert_eq!(h.eval("(progn (goto-char 4) (list (vertical-motion 5) (point)))"), "(1 11)", "TO_THE_END_PAST_THE_LAST_LINE");
        assert_eq!(h.eval("(progn (goto-char (point-max)) (set-window-start nil 1) (scroll-up 1) (window-start))"), "4", "SCROLL_NEAR_THE_END");
        // The refusal is what these answers come from: another line's
        // `display' string shows as its characters while the refused
        // spec is in view, and as itself once it is gone.
        let shown = |h: &mut Hosted| h.vm.frame_snapshot(h.width, h.height).unwrap().windows[0].snapshot.text.utf8.clone();
        h.eval("(progn (put-text-property 4 6 'display \"ZZ\") (goto-char 1) (set-window-start nil 1))");
        assert!(shown(&mut h).starts_with("ab\ncd\n"), "REFUSED_WINDOW_SHOWS_ITS_CHARACTERS: {:?}", shown(&mut h));
        h.eval("(remove-text-properties 1 2 '(display nil))");
        assert!(shown(&mut h).starts_with("ab\nZZ\n"), "ORDINARY_LAYOUT_SHOWS_THE_STRING: {:?}", shown(&mut h));
    }

    /// Composed text (a `composition' property, in the buffer or in a
    /// display string) shows as its characters (VM2-COMPOSITE1), and the
    /// window's other display and invisible properties still show: one
    /// composition never turns the whole window back into its characters.
    #[test]
    fn composed_text_keeps_the_windows_display_elements() {
        let mut h = hosted();
        h.eval(r#"(progn (erase-buffer) (kill-all-local-variables)
          (insert "1 foo\n2 [hidden] seen\n3 lambda\n4 " (propertize "[-]" 'display (propertize "ab" 'composition '((2)))) "\n")
          (put-text-property 3 6 'display "BAR")
          (put-text-property 9 18 'invisible t)
          (compose-region-internal 25 31 ?λ)
          (goto-char 1) (set-window-start nil 1))"#);
        let frame = h.vm.frame_snapshot(h.width, h.height).unwrap();
        let shown = &frame.windows[0].snapshot.text.utf8;
        assert!(shown.starts_with("1 BAR\n2 seen\n3 lambda\n4 ab\n"), "{shown:?}");
        let paint = h.paint();
        let mut first: Vec<_> = paint.glyphs.iter().filter(|g| g.5 == GlyphRowRole::Text && g.2 == 0.0).collect();
        first.sort_by(|a, b| a.1.total_cmp(&b.1));
        assert_eq!(first.iter().map(|g| g.0).collect::<String>(), "1 BAR");
        let width = first.last().map_or(0.0, |g| g.1 + g.3);
        assert_eq!(h.eval("(window-text-pixel-size nil 1 6)"), cons(width, paint.rows[0].height), "measured as painted");
    }

    /// GNU shows a control character as ^X (`ctl-arrow'), a C1 control or
    /// a raw byte as an octal (or `display-raw-bytes-as-hex') escape, a
    /// no-break character as an escape (`nobreak-char-display'), a display
    /// table's glyphs for a character, and a glyphless character as a box
    /// of its pixels: the host paints those glyphs, and every position's
    /// place and the line's size measure as painted.
    #[test]
    fn escapes_glyphless_and_display_table_glyphs_measure_as_painted() {
        let mut h = hosted();
        h.eval("(put 'display-table 'char-table-extra-slots 18) (put 'glyphless-char-display 'char-table-extra-slots 1)");
        for (setup, insert, glyphs) in [
            ("", "(insert \"a\\fb\")", "a^Lb"),
            ("", "(insert \"a\\u0085b\")", "a\\205b"),
            ("(setq ctl-arrow nil)", "(insert \"a\\fb\")", "a\\014b"),
            ("", "(insert \"a\" (string (unibyte-char-to-multibyte #x80)) \"b\")", "a\\200b"),
            ("(setq display-raw-bytes-as-hex t)", "(insert \"a\" (string (unibyte-char-to-multibyte #x80)) \"b\")", "a\\x80b"),
            ("(setq nobreak-char-display 'escape)", "(insert \"a\\u00a0b\")", "a\\ b"),
            ("(setq buffer-display-table (make-char-table 'display-table)) (aset buffer-display-table ?b [?B ?B])", "(insert \"abc\")", "aBBc"),
            ("(setq glyphless-char-display (make-char-table 'glyphless-char-display)) (aset glyphless-char-display #x200b 'thin-space)", "(insert \"a\\u200bb\")", "a\tb"),
            ("(setq glyphless-char-display (make-char-table 'glyphless-char-display)) (aset glyphless-char-display #x200b 'hex-code)", "(insert \"a\\u200bb\")", "a\tb"),
            // (GRAPHICAL . TEXT): the window-system frame's thin space.
            ("(setq glyphless-char-display (make-char-table 'glyphless-char-display)) (aset glyphless-char-display #x200b '(thin-space . zero-width))", "(insert \"a\\u200bb\")", "a\tb"),
        ] {
            h.eval(&format!("(progn (erase-buffer) (kill-all-local-variables) (setq ctl-arrow t display-raw-bytes-as-hex nil nobreak-char-display t glyphless-char-display (make-char-table 'glyphless-char-display)) {setup} {insert} (goto-char 1) (set-window-start nil 1))"));
            let paint = h.paint();
            let mut row: Vec<_> = paint.glyphs.iter().filter(|g| g.5 == GlyphRowRole::Text && g.2 == 0.0).collect();
            row.sort_by(|a, b| a.1.total_cmp(&b.1));
            let painted: String = row.iter().map(|g| g.0).collect();
            assert_eq!(painted, glyphs, "{setup} {insert}: painted");
            let width = row.last().map_or(0.0, |g| g.1 + g.3);
            let end = h.eval("(point-max)").parse::<i64>().unwrap();
            assert_eq!(h.eval(&format!("(window-text-pixel-size nil 1 {end})")), cons(width, paint.rows[0].height), "{setup} {insert}: size");
            for pos in 1..=end {
                h.eval(&format!("(goto-char {pos})"));
                let cursor = h.paint().cursor.unwrap();
                assert_eq!(h.eval(&format!("(pos-visible-in-window-p {pos} nil t)")), format!("({} {})", cursor.0 as i64, cursor.1 as i64), "{setup} {insert}: {pos}");
            }
        }
    }

    /// A string's escape shows in `escape-glyph' over the string's face, as
    /// GNU merges a display vector's face over the face it is in.
    #[test]
    fn a_strings_escape_merges_escape_glyph_over_the_strings_face() {
        let mut h = hosted();
        h.eval("(progn (erase-buffer) (delete-all-overlays) (internal-set-lisp-face-attribute 'escape-glyph :foreground \"#a01020\" nil) (insert \"ab\") (overlay-put (make-overlay 2 2) 'before-string (propertize \"\\f\" 'face '(:background \"#123456\"))) (goto-char 1) (set-window-start nil 1))");
        let frame = h.vm.frame_snapshot(h.width, h.height).unwrap();
        let text = &frame.windows[0].snapshot.text;
        let caret = text.utf8.find('^').expect("the escape's caret is published");
        let face = text.face_runs.iter().find(|run| run.bytes.contains(&caret)).unwrap().face;
        let face = &frame.windows[0].snapshot.faces[face.0 as usize];
        assert_eq!((face.foreground, face.background), ([0xa0, 0x10, 0x20], [0x12, 0x34, 0x56]));
        h.eval("(delete-all-overlays)");
    }

    /// `redisplay' inside a command settles each window's start and end as
    /// the next layout will, so Lisp that asks after it (`sit-for', then
    /// `window-start' and `window-end', as isearch's lazy highlighting does)
    /// sees the display the command will leave; the layout keeps them.
    #[test]
    fn redisplay_settles_the_start_and_end_the_next_layout_shows() {
        let mut h = hosted();
        h.eval("(progn (erase-buffer) (kill-all-local-variables) (dotimes (i 200) (insert (format \"line %d\\n\" i))) (goto-char 1) (set-window-start nil 1))");
        h.paint();
        h.eval("(goto-char (- (point-max) 300))");
        assert_eq!(h.eval("(window-start)"), "1", "NOT_BEFORE_REDISPLAY");
        // Nothing under `inhibit-redisplay', as GNU's.
        let end_before = h.eval("(window-end)");
        assert_eq!(h.eval("(let ((inhibit-redisplay t)) (list (redisplay) (window-start) (window-end)))"), format!("(t 1 {end_before})"), "INHIBITED");
        assert_eq!(h.eval("(redisplay)"), "t");
        let (start, end) = (h.eval("(window-start)"), h.eval("(window-end)"));
        assert_ne!(start, "1", "REDISPLAY_SCROLLS_TO_POINT");
        assert_eq!(end, h.eval("(window-end nil t)"), "THE_END_IS_THE_NEW_DISPLAY_S");
        assert_eq!(h.eval("(and (pos-visible-in-window-p (point)) t)"), "t");
        h.paint();
        assert_eq!((h.eval("(window-start)"), h.eval("(window-end)")), (start, end), "THE_LAYOUT_KEEPS_THEM");
    }

    /// A package's `make-display-table' leaves `standard-display-table' an
    /// empty table; vertical motion (next-line) still runs on the host's
    /// layout rather than refusing.
    #[test]
    fn an_empty_standard_display_table_leaves_motion_to_the_host() {
        let mut h = hosted();
        // disp-table.el's display tables, which this VM has not loaded.
        h.eval("(put 'display-table 'char-table-extra-slots 18)");
        h.eval("(progn (erase-buffer) (insert \"ab\\ncd\\n\") (goto-char 1) (set-window-start nil 1))");
        assert_eq!(h.eval("(let ((standard-display-table (make-char-table 'display-table))) (list (vertical-motion 1) (point)))"), "(1 4)");
    }

    /// What the host does not lay out as GNU displays it answers as the
    /// host paints it, as its plain twin does.
    #[test]
    fn displayed_window_answers_what_the_host_paints() {
        let mut h = hosted();
        h.eval("(put 'display-table 'char-table-extra-slots 18)");
        for (unlike, twin) in [
            ("(setq line-prefix \"> \") (insert \"abc\")".to_owned(), "(insert \"abc\")".to_owned()),
            ("(insert \"a\" (propertize \" \" 'display '(space :width 2 :height 2)) \"c\")".into(), "(insert \"a\" (propertize \" \" 'display '(space :width 2)) \"c\")".into()),
            // The host draws a display table's continuation and truncation
            // glyphs that are characters, in the default face, not a
            // glyph code's own face.
            ("(setq buffer-display-table (make-char-table 'display-table)) (set-char-table-extra-slot buffer-display-table 1 (logior ?| (ash 1 22))) (insert \"abc\")".into(),
             "(setq buffer-display-table (make-char-table 'display-table)) (set-char-table-extra-slot buffer-display-table 1 ?|) (insert \"abc\")".into()),
        ] {
            for (form, unlike_gnu) in [(unlike.as_str(), true), (twin.as_str(), false)] {
                // Hosted since setup's paint.
                h.eval(&format!("(progn (erase-buffer) (delete-all-overlays) (kill-all-local-variables) {form} (goto-char 1) (set-window-start nil 1))"));
                for call in ["(window-text-pixel-size)", "(posn-at-point 2)", "(pos-visible-in-window-p 2)", "(window-end nil t)"] {
                    let answer = h.eval(&format!("(condition-case e {call} (error (car (cdr e))))"));
                    assert!(!answer.starts_with('"'), "{form} {call}: {answer}");
                }
                // Motion, and recentering and scrolling built on it.
                assert_eq!(h.eval("(progn (goto-char 1) (list (vertical-motion 0) (point)))"), "(0 1)", "{form}");
                assert!(h.eval("(condition-case e (progn (recenter) 'ok) (error e))") == "ok", "{form}: recenter");
                // Near the end, a line scroll still advances the start.
                if unlike_gnu {
                    assert_eq!(h.eval("(progn (goto-char (point-max)) (insert \"\\n2\\n3\\n4\") (goto-char (point-max)) (set-window-start nil 1) (scroll-up 1) (window-start))"),
                               h.eval("(save-excursion (goto-char 1) (vertical-motion 1) (point))"), "{form}: scroll-up near the end");
                }
                for scroll in ["(scroll-up 1)", "(scroll-down 1)", "(move-to-window-line nil)", "(line-pixel-height)"] {
                    assert_eq!(h.eval(&format!("(condition-case e (progn {scroll} 'ok) ((beginning-of-buffer end-of-buffer) 'ok) (error e))")), "ok", "{form}: {scroll}");
                }
            }
        }
    }

    /// Goal overshoot on a continued or word-wrapped row lands on that row's
    /// last character, never on the next row's first.
    #[test]
    fn goal_past_continued_or_word_wrapped_row_stays_on_that_row() {
        let mut h = hosted();
        h.eval(r#"(progn (erase-buffer) (kill-all-local-variables)
          (setq truncate-lines nil truncate-partial-width-windows nil word-wrap t)
          (insert "the quick brown fox jumps over the lazy dog\n") (goto-char 1) (set-window-start nil 1))"#);
        h.paint();
        // Row 0 is "the quick brown fox jumps " (word-wrapped before "over").
        let row1 = h.eval("(save-excursion (goto-char 1) (vertical-motion 1) (point))").parse::<i64>().unwrap();
        assert!(row1 > 1 && row1 < 44, "word-wrapped into two rows: row1={row1}");
        // C-e / end-of-visual-line on Row 0 stays at Row 0's last char, not Row 1's first.
        assert_eq!(h.eval("(progn (goto-char 1) (vertical-motion (cons (window-body-width) 0)) (point))"), format!("{}", row1 - 1));
        // C-p from past Row 0's end on Row 1 moves up onto Row 0's last char.
        assert_eq!(h.eval(&format!("(progn (goto-char {row1}) (vertical-motion '(28.0 . -1)) (point))")), format!("{}", row1 - 1));
        // Clicking in the empty space right of Row 0 lands on Row 0's last char.
        let click_x = h.eval("(- (window-body-width nil t) 1)");
        assert_eq!(h.eval(&format!("(nth 1 (posn-at-x-y {click_x} 0))")), format!("{}", row1 - 1));
        // Plain character-wrapped row (including a multibyte last char) also stays on Row 0.
        let cols = h.eval("(window-body-width)").parse::<usize>().unwrap();
        h.eval(&format!(r#"(progn (erase-buffer) (setq truncate-lines nil truncate-partial-width-windows nil word-wrap nil)
          (insert (make-string {} ?a) "λ" (make-string 20 ?b) "\nshort\n") (goto-char 1) (set-window-start nil 1))"#, cols - 1));
        h.paint();
        let char_row1 = h.eval("(save-excursion (goto-char 1) (vertical-motion 1) (point))").parse::<i64>().unwrap();
        assert_eq!(h.eval("(progn (goto-char 1) (vertical-motion '(200 . 0)) (point))"), format!("{}", char_row1 - 1));
        // A non-continued row still lands on its newline.
        assert_eq!(h.eval("(progn (goto-char (- (point-max) 6)) (vertical-motion '(200 . 0)) (point))"),
                   h.eval("(- (point-max) 1)"));
    }

    /// Goal past a truncated row's right edge stops at the first truncated
    /// character, never jumping to the end of the line.
    #[test]
    fn goal_past_truncated_row_stops_at_first_truncated_char() {
        let mut h = hosted();
        h.eval(r#"(progn (erase-buffer) (kill-all-local-variables)
          (setq truncate-lines t auto-hscroll-mode nil)
          (insert (make-string 200 ?a) "\n") (goto-char 1) (set-window-start nil 1))"#);
        h.paint();
        // `window-body-width' counts usable text columns (leaving one column for '$'),
        // so positions 1..=cols fit and pos (cols + 1) is the first truncated char.
        let edge = h.eval("(window-body-width)").parse::<i64>().unwrap() + 1;
        assert_eq!(h.eval("(progn (goto-char 1) (vertical-motion '(200 . 0)) (point))"), format!("{edge}"));
        // With a right fringe, clicking on the right fringe stops at the first truncated char
        // (and returns a valid posn with positive cursor dimensions, not EOL with 0x0).
        h.eval("(set-window-fringes nil 10 10)");
        h.paint();
        let fringe_edge = h.eval("(window-body-width)").parse::<i64>().unwrap() + 1;
        let fringe_x = h.eval("(window-body-width nil t)");
        assert_eq!(h.eval("(progn (goto-char 1) (vertical-motion '(200 . 0)) (point))"), format!("{fringe_edge}"));
        let fringe_posn = h.eval(&format!("(let ((p (posn-at-x-y {fringe_x} 0))) (list (nth 5 p) (> (car (nth 9 p)) 0) (> (cdr (nth 9 p)) 0)))"));
        assert_eq!(fringe_posn, format!("({fringe_edge} t t)"));
    }

    /// `display-line-numbers' never makes `vertical-motion' or
    /// `line-number-display-width' error, and never shifts a column across a
    /// digit-count boundary.
    #[test]
    fn display_line_numbers_motion_never_errors_or_shifts_across_digits() {
        let mut h = hosted();
        h.eval(r#"(progn (erase-buffer) (kill-all-local-variables) (setq truncate-lines t)
          (dotimes (_ 120) (insert "0123456789\n")) (goto-char 1) (set-window-start nil 1))"#);
        h.paint();
        // Unsupported line-number settings must not error in line-number-display-width or vertical-motion.
        for setup in [
            "(setq display-line-numbers 'visual)",
            "(setq display-line-numbers t display-line-numbers-offset 5)",
            "(setq display-line-numbers t display-line-numbers-widen t)",
            "(setq display-line-numbers t) (internal-set-lisp-face-attribute 'line-number :height 200 nil)",
        ] {
            h.eval(&format!("(progn (kill-all-local-variables) (setq truncate-lines t) (internal-set-lisp-face-attribute 'line-number :height 'unspecified nil) {setup})"));
            h.paint();
            assert_eq!(h.eval("(progn (goto-char 1) (list (line-number-display-width t) (vertical-motion '(5 . 1)) (- (point) (line-beginning-position))))"),
                       "(0 1 5)", "{setup}");
        }
        // Across the 2-digit / 3-digit boundary: window-start at line 70 (2 digits in a 20-line window),
        // target at line 85 (where Span::Lines from line 85 sizes 3 digits).
        h.eval(r#"(progn (kill-all-local-variables) (setq truncate-lines t display-line-numbers t)
          (internal-set-lisp-face-attribute 'line-number :height 'unspecified nil)
          (goto-char (+ 1 (* 69 11))) (set-window-start nil (point)))"#);
        h.paint();
        assert_eq!(h.eval("(progn (goto-char (+ 1 (* 69 11) 5)) (vertical-motion '(5.0 . 15)) (- (point) (line-beginning-position)))"), "5");
        assert_eq!(h.eval("(progn (vertical-motion '(5.0 . -15)) (- (point) (line-beginning-position)))"), "5");
    }

    /// Positions scrolled off the left edge of a horizontally scrolled window
    /// are not visible (`posn-at-point' and `pos-visible-in-window-p' are nil),
    /// on both ordinary and cut long lines.
    #[test]
    fn positions_scrolled_off_left_edge_are_not_visible() {
        let mut h = hosted();
        for len in [200, 2000] {
            h.eval(&format!(r#"(progn (erase-buffer) (kill-all-local-variables)
              (setq truncate-lines t auto-hscroll-mode nil)
              (insert (make-string {len} ?x) "\n") (goto-char 1) (set-window-start nil 1)
              (set-window-hscroll nil 50))"#));
            h.paint();
            assert_eq!(h.eval("(list (posn-at-point 5) (pos-visible-in-window-p 5 nil t))"), "(nil nil)", "len={len} non-point");
            assert_eq!(h.eval("(progn (goto-char 5) (list (posn-at-point) (pos-visible-in-window-p 5) (< (car (pos-visible-in-window-p 5 nil t)) 0)))"), "(nil t t)", "len={len} point");
            assert_eq!(h.eval("(list (and (posn-at-point 55) t) (and (pos-visible-in-window-p 55 nil t) t))"), "(t t)", "len={len} visible");
        }
    }

    /// Clicking a short or empty line in a horizontally scrolled window while
    /// point is on another line still reports that row's real row, col, dy and
    /// glyph dimensions, while `posn-at-point' and `pos-visible-in-window-p'
    /// stay nil for left-hidden non-point positions.
    #[test]
    fn posn_at_x_y_on_short_line_under_hscroll_keeps_row_and_size() {
        let mut h = hosted();
        for len in [200, 2000] {
            h.eval(&format!(r#"(progn (erase-buffer) (kill-all-local-variables)
              (setq truncate-lines t auto-hscroll-mode nil)
              (insert (make-string {len} ?x) "\na\n\nc\nd\n")
              (goto-char 150) (set-window-start nil 1) (set-window-hscroll nil 50))"#));
            h.paint();
            let short_nl = len + 6;
            let empty_nl = len + 4;
            let short_click = h.eval("(let ((p (posn-at-x-y 100 (+ 2 (* 3 (frame-char-height)))))) (list (nth 1 p) (nth 6 p) (nth 8 p) (> (car (nth 9 p)) 0) (> (cdr (nth 9 p)) 0)))");
            assert_eq!(short_click, format!("({short_nl} (1 . 3) (100 . 2) t t)"), "len={len} short line");
            let empty_click = h.eval("(let ((p (posn-at-x-y 100 (+ 3 (* 2 (frame-char-height)))))) (list (nth 1 p) (nth 6 p) (nth 8 p) (> (car (nth 9 p)) 0) (> (cdr (nth 9 p)) 0)))");
            assert_eq!(empty_click, format!("({empty_nl} (0 . 2) (100 . 3) t t)"), "len={len} empty line");
            assert_eq!(h.eval(&format!("(list (posn-at-point {short_nl}) (pos-visible-in-window-p {short_nl} nil t))")), "(nil nil)", "len={len} non-point left-hidden");
            assert_eq!(h.eval(&format!("(progn (goto-char {short_nl}) (list (posn-at-point) (pos-visible-in-window-p {short_nl}) (< (car (pos-visible-in-window-p {short_nl} nil t)) 0)))")), "(nil t t)", "len={len} point left-hidden");
        }
    }

    /// Clicking the line-number gutter or left fringe of a horizontally
    /// scrolled window lands on the row's first visible character with real
    /// row, col and dimensions, never off-screen to the left.
    #[test]
    fn posn_at_x_y_on_gutter_or_left_fringe_under_hscroll_lands_on_first_visible_char() {
        let mut h = hosted();
        h.vm.set_display_host(Some(Box::new(crate::fonts::Display::new().unwrap())));
        assert!(h.vm.open_display());
        h.eval(r#"(progn (erase-buffer) (kill-all-local-variables)
          (setq truncate-lines t auto-hscroll-mode nil display-line-numbers t)
          (dotimes (_ 10) (insert (make-string 200 ?a) "\n"))
          (set-window-fringes nil 10 10)
          (goto-char 60) (set-window-start nil 1) (set-window-hscroll nil 50))"#);
        h.paint();
        // Row 5 (line 6) starts at 1 + 5 * 201 = 1006; hscroll 50 puts col 50 at 1056.
        let expected = 1 + 5 * 201 + 50;
        let gutter = h.eval("(let ((p (posn-at-x-y 10 (+ 2 (* 5 (frame-char-height)))))) (list (nth 1 p) (nth 6 p) (> (car (nth 9 p)) 0) (> (cdr (nth 9 p)) 0)))");
        assert_eq!(gutter, format!("({expected} (50 . 5) t t)"), "line-number gutter click");
        let fringe = h.eval("(let ((p (posn-at-x-y 2 (+ 2 (* 5 (frame-char-height))) nil t))) (list (nth 1 p) (nth 5 p) (cdr (nth 6 p)) (> (car (nth 9 p)) 0) (> (cdr (nth 9 p)) 0)))");
        assert_eq!(fringe, format!("(left-fringe {expected} 5 t t)"), "left-fringe click");
    }

    /// A window starting on invisible text (folded Org heading) still shows
    /// `(window-start)' as visible at `(0 . 0)`.
    #[test]
    fn window_start_on_invisible_text_is_visible() {
        let mut h = hosted();
        h.eval(r#"(progn (erase-buffer) (kill-all-local-variables)
          (insert (propertize "**" 'invisible t) " Heading\n")
          (goto-char 1) (set-window-start nil 1))"#);
        h.paint();
        assert_eq!(h.eval("(list (pos-visible-in-window-p 1) (pos-visible-in-window-p 1 nil t))"), "(t (0 0))");
        assert_eq!(h.eval("(let ((p (posn-at-point 1))) (list (nth 1 p) (nth 2 p)))"), "(1 (0 . 0))");
    }

    /// Queries mirror unibyte buffers before reading, both for the window's
    /// buffer (`pos-visible-in-window-p', `posn-at-point') and another buffer
    /// (`vertical-motion', `buffer-text-pixel-size').
    #[test]
    fn unibyte_buffer_queries_mirror_before_reading() {
        let mut h = hosted();
        h.eval(r#"(progn (erase-buffer) (kill-all-local-variables) (set-buffer-multibyte nil)
          (insert "bytes\nline") (goto-char 1) (set-window-start nil 1))"#);
        assert_eq!(h.eval("(list (pos-visible-in-window-p 3) (and (posn-at-point 3) t))"), "(t t)");
        // Another unmirrored unibyte buffer (buffer != window's buffer).
        assert_eq!(h.eval(r#"(let ((u (get-buffer-create "uni-other")))
          (with-current-buffer u (erase-buffer) (set-buffer-multibyte nil) (insert "ab\ncd\n") (goto-char 1)
            (list (vertical-motion 1) (point) (> (cdr (buffer-text-pixel-size u)) 0))))"#), "(1 4 t)");
    }

    /// `window-text-pixel-size' clamps its width cap at 0 when a zero-width
    /// window has no right fringe.
    #[test]
    fn window_text_pixel_size_clamps_negative_width_at_zero() {
        let mut h = hosted();
        let half = h.width / 4;
        h.eval(&format!(r#"(progn (erase-buffer) (kill-all-local-variables) (insert "abc\n")
          (goto-char 1) (set-window-start nil 1) (set-window-fringes nil 0 0)
          (set-window-margins nil 20 0) (set-window-new-pixel nil {half})
          (split-window-internal nil {half} t 0.5))"#));
        assert_eq!(h.eval("(window-text-pixel-size)"), "(0 . 0)");
    }

    /// `cut_span` polls quit in its line loop so C-g interrupts a long
    /// truncated buffer.
    #[test]
    fn cut_span_polls_quit_in_its_loop() {
        struct QuittingHost { host: Host, signal: std::sync::Arc<romacs_vm::QuitSignal>, calls: Rc<std::cell::Cell<usize>> }
        impl romacs_vm::LayoutHost for QuittingHost {
            fn measure(&mut self, input: &romacs_layout_input::MeasureInput, columns: &dyn romacs_layout_input::Columns) -> Result<romacs_layout_input::Measured, String> {
                self.host.measure(input, columns)
            }
            fn lay_out(&mut self, frame: &romacs_layout_input::FrameSnapshot, columns: &dyn romacs_layout_input::Columns) -> Result<Vec<romacs_vm::WindowEnd>, String> {
                let n = self.calls.get() + 1;
                self.calls.set(n);
                if n == 1 { self.signal.interrupt(); }
                self.host.lay_out(frame, columns)
            }
            fn query(&mut self, view: &dyn romacs_layout_input::TextView, ctx: &romacs_layout_input::WindowCtx<'_>, columns: &dyn romacs_layout_input::Columns, query: romacs_layout_input::Query) -> Result<romacs_layout_input::Reply, String> {
                let n = self.calls.get() + 1;
                self.calls.set(n);
                if n == 1 { self.signal.interrupt(); }
                self.host.query(view, ctx, columns, query)
            }
        }
        let mut h = hosted();
        h.eval(r#"(progn (erase-buffer) (kill-all-local-variables) (setq truncate-lines t)
          (dotimes (_ 20) (insert (make-string 1000 ?x) "\n")) (goto-char 1) (set-window-start nil 1))"#);
        let calls = Rc::new(std::cell::Cell::new(0));
        let signal = h.vm.quit_signal();
        h.vm.set_layout_host(Some(Box::new(QuittingHost { host: Host { engine: h.engine.clone() }, signal, calls: calls.clone() })));
        h.vm.enter_busy();
        let result = h.vm.eval_source("(condition-case nil (window-text-pixel-size) (quit 'quitted))").unwrap().display().unwrap();
        h.vm.leave_busy();
        assert_eq!(result, "quitted");
        assert!(calls.get() < 5, "cut_span did not poll quit: {} calls", calls.get());
    }

    /// `cut_rows` uses `row_floor_of` for zoomed-out rows, `cut_span` bounds
    /// width by `Y-LIMIT`, and keeps the trailing row for `IGNORE-LINE-AT-END`.
    #[test]
    fn cut_rows_and_cut_span_zoom_ylimit_and_ignore_end() {
        let mut h = hosted();
        // 1. Zoomed-out rows (`row_floor_of` < frame line height): bottom visible row must report visible.
        h.eval(r#"(progn (erase-buffer) (kill-all-local-variables) (setq truncate-lines t)
          (set (make-local-variable 'face-remapping-alist) '((default (:height 0.5))))
          (insert (make-string 1000 ?x) "\n")
          (dotimes (i 40) (insert (format "r%02d\n" i)))
          (goto-char 1) (set-window-start nil 1))"#);
        let paint = h.paint();
        let frame_rows = (paint.window_height / h.eval("(frame-char-height)").parse::<u32>().unwrap()) as usize;
        assert!(paint.rows.len() > frame_rows + 2, "zoomed-out text shows more rows than frame lines: {} vs {frame_rows}", paint.rows.len());
        // Pick a row strictly beyond frame_rows that is still fully inside the window body.
        let deep_row = frame_rows + 2;
        assert!(paint.rows[deep_row].y + paint.rows[deep_row].height <= paint.window_height as f32);
        let pos = 1002 + (deep_row - 1) * 4;
        assert_eq!(h.eval(&format!("(pos-visible-in-window-p {pos})")), "t", "zoomed-out row {deep_row} at pos {pos}");

        // 2. Y-LIMIT bounds the layout's height so a wide line below Y-LIMIT does not leak into width
        // (both with a long line beyond Y-LIMIT and inside cut_span's own bounded chunk).
        h.eval(r#"(progn (erase-buffer) (kill-all-local-variables) (setq truncate-lines t)
          (dotimes (i 20) (insert (if (= i 9) (make-string 60 ?w) "abcde") "\n"))
          (insert (make-string 1000 ?x) "\n") (goto-char 1) (set-window-start nil 1))"#);
        h.paint();
        let line_h = h.eval("(frame-char-height)").parse::<i64>().unwrap();
        let col_w = h.eval("(frame-char-width)").parse::<i64>().unwrap();
        assert_eq!(h.eval(&format!("(window-text-pixel-size nil 1 (point-max) nil {})", 5 * line_h)),
                   format!("({} . {})", 5 * col_w, 5 * line_h));
        h.eval(r#"(progn (erase-buffer) (kill-all-local-variables) (setq truncate-lines t)
          (insert (propertize "ab\n" 'face 'hosted-big) "abcde\n" (make-string 60 ?w) "\n" (make-string 1000 ?x) "\n")
          (goto-char 1) (set-window-start nil 1))"#);
        assert_eq!(h.eval(&format!("(car (window-text-pixel-size nil 1 (point-max) nil {}))", 2 * line_h)),
                   h.eval(&format!("(car (window-text-pixel-size nil 1 10 nil {}))", 2 * line_h)));

        // 3. IGNORE-LINE-AT-END keeps the trailing row at `to` (both after a short line and after a long line).
        h.eval(r#"(progn (erase-buffer) (kill-all-local-variables) (setq truncate-lines t)
          (insert (make-string 1000 ?x) "\nabc\ndef\n") (goto-char 1) (set-window-start nil 1))"#);
        assert_eq!(h.eval("(cdr (window-text-pixel-size nil 1 1006 nil nil nil t))"), format!("{}", 2 * line_h));
        assert_eq!(h.eval("(cdr (window-text-pixel-size nil 1 1002 nil nil nil t))"), format!("{line_h}"));
    }

    /// `posn-at-point' and `posn-at-x-y' carry a `display' image spec (text
    /// property or overlay) in slot 7 with glyph-relative object x/y in
    /// slot 8, and a single-row `display' string as `(STRING . POS)' in
    /// slot 4; clicks beside or below the glyph leave both nil.
    #[test]
    fn posn_carries_display_image_and_string_objects() {
        let mut h = hosted();
        h.vm.set_display_host(Some(Box::new(crate::fonts::Display::new().unwrap())));
        assert!(h.vm.open_display());
        let svg = r#"(image :type svg :data "<svg xmlns='http://www.w3.org/2000/svg' width='40' height='70'><rect width='40' height='70'/></svg>")"#;
        h.eval(&format!(r#"(progn (erase-buffer) (kill-all-local-variables)
          (insert "a" (propertize "pic" 'display '{svg}) "b\n"
                  "x" "ov" "y\n"
                  "m" (propertize "d" 'display "DISP") "n")
          (overlay-put (make-overlay 8 10) 'display '{svg})
          (goto-char 1) (set-window-start nil 1))"#));
        h.paint();
        // Text-property image at pos 2 ("pic"): posn-at-point and posn-at-x-y.
        let left: i64 = h.eval("(car (nth 2 (posn-at-point 2)))").parse().unwrap();
        let top: i64 = h.eval("(cdr (nth 2 (posn-at-point 2)))").parse().unwrap();
        assert_eq!(h.eval("(let ((p (posn-at-point 2))) (list (car (nth 7 p)) (nth 8 p) (nth 9 p)))"),
                   "(image (0 . 0) (40 . 70))", "posn-at-point on text-property image");
        assert_eq!(h.eval(&format!("(let ((p (posn-at-x-y {} {}))) (list (eq (nth 7 p) (get-text-property 2 'display)) (nth 8 p) (nth 9 p)))", left + 13, top + 29)),
                   "(t (13 . 29) (40 . 70))", "posn-at-x-y inside text-property image");
        assert_eq!(h.eval(&format!("(nth 7 (posn-at-x-y {} {}))", left + 40 + 3, top + 10)),
                   "nil", "posn-at-x-y beside text-property image");
        // Overlay image at pos 8 ("ov").
        let ov_left: i64 = h.eval("(car (nth 2 (posn-at-point 8)))").parse().unwrap();
        let ov_top: i64 = h.eval("(cdr (nth 2 (posn-at-point 8)))").parse().unwrap();
        assert_eq!(h.eval(&format!("(let ((p (posn-at-x-y {} {}))) (list (car (nth 7 p)) (nth 8 p)))", ov_left + 7, ov_top + 11)),
                   "(image (7 . 11))", "posn-at-x-y inside overlay image");
        // Display string "DISP" at pos 13 ("d"): posn-at-point and posn-at-x-y.
        let ds_left: i64 = h.eval("(car (nth 2 (posn-at-point 13)))").parse().unwrap();
        let ds_top: i64 = h.eval("(cdr (nth 2 (posn-at-point 13)))").parse().unwrap();
        let col_w: i64 = h.eval("(frame-char-width)").parse().unwrap();
        assert_eq!(h.eval("(nth 4 (posn-at-point 13))"), "(\"DISP\" . 0)", "posn-at-point on display string");
        assert_eq!(h.eval(&format!("(nth 4 (posn-at-x-y {} {}))", ds_left + 2 * col_w + 1, ds_top + 2)),
                   "(\"DISP\" . 2)", "posn-at-x-y inside display string");
        assert_eq!(h.eval(&format!("(nth 4 (posn-at-x-y {} {}))", ds_left - 2, ds_top + 2)),
                   "nil", "posn-at-x-y before display string");
        assert_eq!(h.eval(&format!("(list (nth 4 (posn-at-x-y {} {})) (nth 7 (posn-at-x-y {} {})))", ds_left + 2, ds_top + 100, left + 10, ds_top + 100)),
                   "(nil nil)", "posn-at-x-y below last row");
    }

    #[test]
    fn posn_at_xy_ignores_blank_strip_above_short_image() {
        let mut h = hosted();
        h.vm.set_display_host(Some(Box::new(crate::fonts::Display::new().unwrap())));
        assert!(h.vm.open_display());
        let svg = r#"(image :type svg :data "<svg xmlns='http://www.w3.org/2000/svg' width='12' height='10'><rect width='12' height='10'/></svg>")"#;
        h.eval(&format!(r#"(progn (erase-buffer) (kill-all-local-variables)
          (insert (propertize "BIG" 'face 'hosted-big) (propertize "p" 'display '{svg}) "end\n")
          (goto-char 1) (set-window-start nil 1))"#));
        h.paint();
        let left: i64 = h.eval("(car (nth 2 (posn-at-point 4)))").parse().unwrap();
        let top: i64 = h.eval("(cdr (nth 2 (posn-at-point 4)))").parse().unwrap();
        assert!(top > 4, "short image should sit below row top: top={top}");
        assert_eq!(h.eval(&format!("(nth 7 (posn-at-x-y {} {}))", left + 5, 1)), "nil", "click above short image");
        assert_eq!(h.eval(&format!("(car (nth 7 (posn-at-x-y {} {})))", left + 5, top + 5)), "image", "click inside short image");
    }

    #[test]
    fn window_start_mid_row_anchors_visible_posn_and_motion() {
        let mut h = hosted();
        // Wrapped line: 200 chars -> set window-start mid-row at pos 15.
        h.eval(r#"(progn (erase-buffer) (kill-all-local-variables) (setq truncate-lines nil)
          (insert (make-string 200 ?a) "\n") (set-window-start nil 15) (goto-char 15))"#);
        h.paint();
        assert_eq!(h.eval("(pos-visible-in-window-p 15 nil t)"), "(0 0)");
        assert_eq!(h.eval("(nth 6 (posn-at-point 15))"), "(0 . 0)");
        assert_eq!(h.eval("(nth 1 (posn-at-x-y 0 0))"), "15");
        // Truncated line: mid-line window-start anchors (vertical-motion 0).
        h.eval("(progn (setq truncate-lines t) (set-window-start nil 15) (goto-char 30) (vertical-motion 0))");
        assert_eq!(h.eval("(point)"), "15");
    }

    #[test]
    fn just_visible_keeps_start_across_invisible_fold_taller_than_window() {
        let mut h = hosted();
        // Noforce start + non-zero vscroll reaches `shown_just_visible`.
        h.eval(r#"(progn (erase-buffer) (kill-all-local-variables)
          (insert "header\n")
          (let ((s (point)))
            (dotimes (i 50) (insert (format "hidden %d\n" i)))
            (put-text-property s (point) 'invisible t))
          (insert "after fold\n")
          (set-window-start nil 1 t)
          (set-window-vscroll nil 1)
          (goto-char (1- (point-max))))"#);
        h.paint();
        assert_eq!(h.eval("(window-start)"), "1");
        assert_eq!(h.eval("(pos-visible-in-window-p (point))"), "t");
        // `to == point` with a 2-line fold: the first pass stops at `point`
        // (wanted = rows_held(body + vscroll) + 1 = R + 2 newlines: R visible +
        // 2 invisible), leaving a trailing `\n` whose phantom empty row sits on
        // the bottom visible row (`y + h == body`), where `point`'s real line fits.
        h.eval(r#"(progn (erase-buffer) (kill-all-local-variables)
          (let ((rows (/ (window-body-height nil t) (frame-char-height))))
            (insert "header\n")
            (let ((s (point)))
              (insert "hidden 0\nhidden 1\n")
              (put-text-property s (point) 'invisible t))
            (dotimes (i (1- rows)) (insert (format "row %d\n" i)))
            (let ((target (point)))
              (insert "target\nafter\n")
              (set-window-start nil 1 t)
              (set-window-vscroll nil 1)
              (goto-char target))))"#);
        h.paint();
        assert_eq!(h.eval("(window-start)"), "1");
        assert_eq!(h.eval("(pos-visible-in-window-p (point))"), "t");
    }

    #[test]
    fn scroll_preserve_utf8_line_numbers_and_offscreen() {
        let mut h = hosted();
        h.eval(r#"(progn (erase-buffer) (kill-all-local-variables) (setq scroll-preserve-screen-position t display-line-numbers t)
          (dotimes (i 160) (insert (propertize (format "L%03d café naïve résumé αβγδ 0123456789\n" i) 'face 'bold)))
          (goto-char 1) (forward-line 4) (forward-char 8) (set-window-start nil 1))"#);
        h.paint();
        assert_eq!(h.eval("(let ((c0 (- (point) (line-beginning-position)))) (scroll-up) (let ((c1 (- (point) (line-beginning-position)))) (scroll-down) (list c0 c1 (- (point) (line-beginning-position)))))"), "(8 8 8)");
        h.eval("(progn (goto-char 1) (set-window-start nil 5000 t))");
        assert_eq!(h.eval("(progn (scroll-up) (> (window-start) 1))"), "t");
    }

    #[test]
    fn window_scroll_functions_fires_once_across_redisplay_and_paint() {
        let mut h = hosted();
        h.eval(r#"(progn (erase-buffer) (kill-all-local-variables)
          (unless (fboundp 'run-hook-with-args) (fset 'run-hook-with-args (lambda (h &rest a) (mapc (lambda (f) (apply f a)) (symbol-value h)))))
          (dotimes (i 120) (insert (format "line %d\n" i))) (goto-char 1) (set-window-start nil 1)
          (defvar wsf-log nil) (setq wsf-log nil window-scroll-functions (list (lambda (_w s) (push s wsf-log)))))"#);
        h.paint();
        h.eval("(progn (setq wsf-log nil) (goto-char (point-max)) (redisplay))");
        let a = h.eval("(length wsf-log)");
        h.paint();
        assert_eq!((a.as_str(), h.eval("(length wsf-log)").as_str()), ("1", "1"), "redisplay + paint");
        h.eval("(progn (goto-char 1) (set-window-start nil 1))");
        h.paint();
        h.eval("(progn (setq wsf-log nil) (scroll-up 5) (redisplay))");
        let b = h.eval("(length wsf-log)");
        h.paint();
        assert_eq!((b.as_str(), h.eval("(length wsf-log)").as_str()), ("1", "1"), "explicit scroll + redisplay");
    }

    #[test]
    fn window_scroll_functions_error_and_reentry() {
        let mut h = hosted();
        h.eval(r#"(progn (erase-buffer) (kill-all-local-variables)
          (unless (fboundp 'run-hook-with-args) (fset 'run-hook-with-args (lambda (h &rest a) (mapc (lambda (f) (apply f a)) (symbol-value h)))))
          (dotimes (i 120) (insert (format "line %d\n" i))) (goto-char 1) (set-window-start nil 1)
          (defvar wsf-calls 0))"#);
        h.paint();
        h.eval(r#"(progn (setq wsf-calls 0 window-scroll-functions (list (lambda (_w _s) (setq wsf-calls (1+ wsf-calls)) (error "boom"))))
          (goto-char (point-max)))"#);
        assert_eq!(h.eval("(list (redisplay) wsf-calls)"), "(t 1)", "hook error must not abort redisplay");
        h.eval("(progn (setq window-scroll-functions nil) (goto-char 1) (set-window-start nil 1))");
        h.paint();
        h.eval("(progn (setq wsf-calls 0 window-scroll-functions \
            (list (lambda (w s) (setq wsf-calls (1+ wsf-calls)) (set-window-start w (max 1 (1- s))) (redisplay)))) \
          (goto-char (point-max)))");
        assert_eq!(h.eval("(list (redisplay) wsf-calls)"), "(t 1)", "hook calling redisplay must not recurse");
        h.eval("(progn (setq window-scroll-functions nil) (goto-char 1) (set-window-start nil 1))");
        h.paint();
        h.eval("(progn (setq wsf-calls 0 window-scroll-functions \
            (list (lambda (w s) (setq wsf-calls (1+ wsf-calls)) (set-window-start w (max 1 (1- s))) (redisplay)))) \
          (goto-char (point-max)))");
        h.paint();
        assert_eq!(h.eval("wsf-calls"), "1", "paint scroll hook calling redisplay must not recurse");
    }

    /// Text faces and overlay faces read as the query asks (L3-3) answer as
    /// the copied text does: every motion, visibility and position query
    /// over text in taller, shorter, proportional, bold and colour faces,
    /// as text properties, face lists and overlays, with the region shown,
    /// matches the same queries once an overlay sends the window to
    /// ShownText; the plain view copies nothing, and makes a face it met
    /// for the first time once; a face overlay that comes to hide text
    /// sends the window back to ShownText.
    #[test]
    fn read_time_faces_answer_as_the_copied_text_does() {
        let mut h = hosted();
        h.eval(r#"(progn (erase-buffer) (kill-all-local-variables) (setq truncate-lines nil) (delete-other-windows-internal)
          (dotimes (i 90)
            (insert (propertize (format "w%d " i) 'face (nth (% i 7) '(hosted-big bold hosted-small hosted-sans font-lock-keyword-face (bold hosted-small) nil)))
                    (make-string (* 7 (% i 11)) ?x) "\n"))
          (dotimes (i 30) (overlay-put (make-overlay (+ 3 (* i 97)) (+ 9 (* i 97))) 'face (if (= (% i 2) 0) 'hosted-big 'italic)))
          (setq transient-mark-mode t) (goto-char 200) (set-mark 400) (goto-char 1) (set-window-start nil 1)
          (defun l3-probe ()
            (let (out)
              (dolist (p '(1 150 900 2000 3100))
                (goto-char p) (set-window-start nil 1)
                (push (list (vertical-motion 3) (point)) out)
                (goto-char p) (push (list (vertical-motion '(4 . -5)) (point)) out)
                (goto-char p) (recenter) (redisplay) (push (list (window-start) (window-end nil t)) out)
                (push (pos-visible-in-window-p p nil t) out)
                (push (nth 2 (posn-at-point p)) out)
                (goto-char p) (recenter 2) (redisplay) (push (window-start) out)
                (condition-case nil (scroll-up 4) (error nil)) (redisplay) (push (list (window-start) (point)) out))
              (nreverse out)))
          (defun l3-count (name) (or (nth 2 (assq name (romacs--host-calls))) 0)))"#);
        h.paint();
        let counts = |h: &mut Hosted| h.eval("(list (l3-count 'layout.shown-query) (l3-count 'layout.face-miss))");
        let before = counts(&mut h);
        let plain = h.eval("(l3-probe)");
        let cold = counts(&mut h);
        assert_eq!(h.eval("(l3-probe)"), plain, "a warm view answers as the cold one");
        assert_eq!(counts(&mut h), cold, "a warm view copies nothing and misses no face");
        let parse = |s: &str| s.trim_matches(|c| c == '(' || c == ')').split(' ').map(|n| n.parse::<u64>().unwrap()).collect::<Vec<_>>();
        let (before, cold) = (parse(&before), parse(&cold));
        assert_eq!(cold[0], before[0], "the plain view copied text");
        assert!(cold[1] > before[1], "a cold view met no face to make: {cold:?}");
        h.eval("(progn (setq l3-empty (make-overlay 1 2)) (overlay-put l3-empty 'before-string \"\"))");
        let shown = h.eval("(l3-probe)");
        assert!(parse(&counts(&mut h))[0] > cold[0], "the overlay did not send the window to ShownText");
        assert_eq!(plain, shown);
        // An overlay that came to hide text sends the window back.
        h.eval("(delete-overlay l3-empty)");
        let face_only = parse(&counts(&mut h));
        h.eval("(l3-probe)");
        assert_eq!(parse(&counts(&mut h))[0], face_only[0], "face overlays alone copied text");
        h.eval("(overlay-put (car (overlays-in 3 4)) 'invisible t)");
        h.eval("(l3-probe)");
        assert!(parse(&counts(&mut h))[0] > face_only[0], "an overlay made invisible stayed on the plain view");
    }

    /// On a cold table each round of a row-bounded query makes narrow
    /// faces, so lines that wrapped fit a row, the next round reaches
    /// further and meets faces no round met before; the reply waits for
    /// every face, as ShownText's does (motion's L3-3 review).
    #[test]
    fn a_cold_table_meeting_new_faces_each_round_answers_as_shown_text() {
        let mut h = hosted();
        h.eval(r##"(progn (erase-buffer) (kill-all-local-variables) (setq truncate-lines nil) (delete-other-windows-internal)
          (dotimes (i 600)
            (insert (propertize (concat (format "l%d " i) (make-string 140 ?x) "\n")
                                'face (list :height (+ 0.4 (* 0.03 (% i 5))) :foreground (format "#00%04x" i)))))
          (defun l3-count (name) (or (nth 2 (assq name (romacs--host-calls))) 0))
          (defun l3-probe () (goto-char 1) (list (vertical-motion 300) (point))))"##);
        let misses = |h: &mut Hosted| h.eval("(l3-count 'layout.face-miss)").parse::<u64>().unwrap();
        let before = misses(&mut h);
        let plain = h.eval("(l3-probe)");
        let rounds = misses(&mut h) - before;
        h.eval("(overlay-put (make-overlay 1 2) 'before-string \"\")");
        assert_eq!(plain, h.eval("(l3-probe)"), "the plain view answered unlike ShownText");
        assert!(rounds >= 5, "the query met its faces in {rounds} rounds, not 5 or more");
    }

    #[test]
    fn non_plain_upward_jump_wrapped_boundary() {
        let mut h = hosted();
        h.eval(r#"(progn (erase-buffer) (kill-all-local-variables)
          (setq truncate-lines nil truncate-partial-width-windows nil scroll-conservatively 0 scroll-margin 0)
          (let ((rows (/ (window-body-height nil t) (frame-char-height))))
            (dotimes (i 15) (insert (format "pad %d\n" i)))
            (let ((wrap-start (point)))
              (insert (propertize (make-string 100 ?a) 'face 'bold) "\n")
              (dotimes (i (- rows 3)) (insert (format "mid %d\n" i)))
              (let ((ws (point))) (dotimes (i 30) (insert (format "tail %d\n" i))) (set-window-start nil ws t) (goto-char (+ wrap-start 20))))))"#);
        h.paint();
        let (ws, pt_line): (i64, i64) = (h.eval("(window-start)").parse().unwrap(), h.eval("(line-beginning-position)").parse().unwrap());
        assert!(ws < pt_line, "wrapped upward jump > body_rows must centre ({ws} vs {pt_line})");
    }

    /// C-n near the window's bottom in an Org buffer, over tall headings,
    /// wrapped lines and folded subtrees, moves point on every key and
    /// signals nothing.
    #[test]
    fn next_line_near_the_bottom_over_tall_and_wrapped_rows() {
        std::thread::Builder::new().stack_size(64 << 20).spawn(|| {
            let mut vm = Vm::new();
            vm.set_frame_geometry(600, 410, 20, 10).unwrap();
            vm.set_display_host(Some(Box::new(crate::fonts::Display::new().unwrap())));
            crate::test_home::private_home(&mut vm, "next-line-near-bottom");
            crate::startup::initialize_loadup(&mut vm, crate::startup::Launch::Loadup, None).unwrap();
            let engine = Rc::new(RefCell::new(romacs_layout::LayoutEngine::new().unwrap()));
            vm.set_layout_host(Some(Box::new(Host { engine })));
            vm.eval_source(r#"(progn (switch-to-buffer (get-buffer-create "notes.org"))
              (setq noninteractive nil truncate-partial-width-windows nil)
              (org-mode)
              (setq truncate-lines nil)
              (face-remap-add-relative 'org-level-1 :height 1.6)
              (insert "* A first heading long enough that it wraps onto a second screen row of this window, and on\n")
              (dotimes (i 40)
                (insert (format "* Heading %d\n" i) "A body line long enough to wrap " (make-string (* 9 (1+ (% i 5))) ?w) " onto the next screen rows\n"
                        "** Folded\nfolded body\nmore folded body\n"))
              (font-lock-ensure)
              (goto-char 1)
              (while (re-search-forward "^\\*\\* Folded" nil t) (org-fold-subtree t))
              (goto-char 1) (set-window-start nil 1))"#).unwrap();
            vm.display_apply_layout(&[]).unwrap();
            let point = |vm: &mut Vm| vm.eval_source("(point)").unwrap().display().unwrap().parse::<i64>().unwrap();
            let mut at = point(&mut vm);
            for _ in 0..60 {
                vm.set_host_input(Some(Box::new(Keys([14].into()))));
                let step = vm.host_command().unwrap();
                assert!(step.signal.is_none(), "{step:?}");
                let next = point(&mut vm);
                assert!(next > at, "C-n moved from {at} to {next}");
                at = next;
            }
            vm.set_host_input(None);
            assert_eq!(vm.eval_source("last-command").unwrap().display().unwrap(), "next-line");
        }).unwrap().join().unwrap();
    }
}
