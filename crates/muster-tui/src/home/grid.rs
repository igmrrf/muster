//! Pure 12-column Home grid math (SPEC §7.1, §4.3): widget cells, responsive placement for the
//! `Wide` (true grid) and `Medium` (2-column reflow) breakpoints, reading order for `tab` focus
//! and the 1-column `Narrow` stack, plus overlap / bounds checks used by the Layout Editor.

use ratatui::layout::Rect;

/// Number of grid columns on every Home page.
pub const GRID_COLS: u16 = 12;

/// Upper bound for a widget height / row coordinate (keeps the grid finite).
pub const MAX_GRID_ROWS: u16 = 96;

/// One widget's position on the grid, in grid units.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    pub col: u16,
    pub row: u16,
    pub w: u16,
    pub h: u16,
}

impl Cell {
    #[must_use]
    pub const fn new(col: u16, row: u16, w: u16, h: u16) -> Self {
        Self { col, row, w, h }
    }

    /// Clamp into the 12-column grid: `1 <= w <= 12`, `col + w <= 12`, `h >= 1`.
    #[must_use]
    pub fn sanitized(self) -> Self {
        let w = self.w.clamp(1, GRID_COLS);
        let col = self.col.min(GRID_COLS - w);
        let h = self.h.clamp(1, MAX_GRID_ROWS);
        let row = self.row.min(MAX_GRID_ROWS - h);
        Self { col, row, w, h }
    }

    /// Whether the cell lies fully inside the grid.
    #[must_use]
    pub const fn in_bounds(self) -> bool {
        self.w >= 1
            && self.h >= 1
            && self.col + self.w <= GRID_COLS
            && self.row + self.h <= MAX_GRID_ROWS
    }

    /// Whether two cells share at least one grid square.
    #[must_use]
    pub const fn overlaps(self, other: Self) -> bool {
        self.col < other.col + other.w
            && other.col < self.col + self.w
            && self.row < other.row + other.h
            && other.row < self.row + self.h
    }

    const fn bottom(self) -> u16 {
        self.row + self.h
    }
}

/// Widget indices in reading order (row, then column, then declaration order).
#[must_use]
pub fn reading_order(cells: &[Cell]) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..cells.len()).collect();
    idx.sort_by_key(|&i| (cells[i].row, cells[i].col, i));
    idx
}

/// Whether `candidate` (the new geometry for `cells[moving]`) stays in the grid without
/// overlapping any other widget.
#[must_use]
pub fn can_place(cells: &[Cell], moving: Option<usize>, candidate: Cell) -> bool {
    candidate.in_bounds()
        && cells
            .iter()
            .enumerate()
            .all(|(i, c)| Some(i) == moving || !c.overlaps(candidate))
}

/// First free `w x h` slot in reading order (used by the Layout Editor `a` add action).
///
/// `None` when the page has no room left: the caller refuses the add rather than overlap.
#[must_use]
pub fn find_free_slot(cells: &[Cell], w: u16, h: u16) -> Option<Cell> {
    let w = w.clamp(1, GRID_COLS);
    let h = h.clamp(1, MAX_GRID_ROWS);
    let bottom = cells.iter().map(|c| c.bottom()).max().unwrap_or(0);
    for row in 0..=bottom.min(MAX_GRID_ROWS - h) {
        for col in 0..=(GRID_COLS - w) {
            let cand = Cell::new(col, row, w, h);
            if can_place(cells, None, cand) {
                return Some(cand);
            }
        }
    }
    None
}

/// Total grid rows used by a page (at least 1).
#[must_use]
pub fn total_rows(cells: &[Cell]) -> u16 {
    cells
        .iter()
        .map(|c| c.sanitized().bottom())
        .max()
        .unwrap_or(1)
        .max(1)
}

/// Scale `units` of `total` onto `len` terminal cells with cumulative rounding (no drift).
fn scale(units: u16, total: u16, len: u16) -> u16 {
    let total = u32::from(total.max(1));
    let v = (u32::from(units) * u32::from(len) + total / 2) / total;
    u16::try_from(v.min(u32::from(len))).unwrap_or(len)
}

fn shrink_for_gap(r: Rect, area: Rect, gap: u16) -> Rect {
    if gap == 0 {
        return r;
    }
    let right_edge = r.x + r.width >= area.x + area.width;
    let bottom_edge = r.y + r.height >= area.y + area.height;
    let w = if right_edge {
        r.width
    } else {
        r.width.saturating_sub(gap)
    };
    let h = if bottom_edge {
        r.height
    } else {
        r.height.saturating_sub(gap.min(1))
    };
    Rect::new(r.x, r.y, w, h)
}

/// `Wide` breakpoint: the true 12-column grid scaled to `area` (rows fill the height).
#[must_use]
pub fn layout_grid(cells: &[Cell], area: Rect, gap: u16) -> Vec<Rect> {
    let rows = total_rows(cells);
    cells
        .iter()
        .map(|c| {
            let c = c.sanitized();
            let x0 = scale(c.col, GRID_COLS, area.width);
            let x1 = scale(c.col + c.w, GRID_COLS, area.width);
            let y0 = scale(c.row, rows, area.height);
            let y1 = scale(c.bottom(), rows, area.height);
            let r = Rect::new(
                area.x + x0,
                area.y + y0,
                x1.saturating_sub(x0),
                y1.saturating_sub(y0),
            );
            shrink_for_gap(r, area, gap)
        })
        .collect()
}

/// Reflowed 2-column geometry (in grid units: `col` is 0 or 6, `w` is 6 or 12).
#[must_use]
pub fn two_column_cells(cells: &[Cell]) -> Vec<Cell> {
    let mut out = vec![Cell::new(0, 0, 12, 1); cells.len()];
    let (mut left, mut right) = (0u16, 0u16);
    for i in reading_order(cells) {
        let c = cells[i].sanitized();
        if c.w >= 10 {
            let y = left.max(right);
            out[i] = Cell::new(0, y, 12, c.h);
            left = y + c.h;
            right = left;
        } else {
            let to_left = left < right || (left == right && c.col < 6);
            if to_left {
                out[i] = Cell::new(0, left, 6, c.h);
                left += c.h;
            } else {
                out[i] = Cell::new(6, right, 6, c.h);
                right += c.h;
            }
        }
    }
    out
}

/// `Medium` breakpoint: 2-column reflow (widgets `w >= 10` span both columns) scaled to `area`.
#[must_use]
pub fn layout_two_column(cells: &[Cell], area: Rect, gap: u16) -> Vec<Rect> {
    layout_grid(&two_column_cells(cells), area, gap)
}

/// Split `area` vertically into a 1-row strip per non-focused widget and the rest for the
/// focused one (`rail` preset at the `Narrow` breakpoint: borderless rules, no boxes).
/// Returns `(widget index, rect)` in reading order.
#[must_use]
pub fn narrow_stack(cells: &[Cell], focused: usize, area: Rect) -> Vec<(usize, Rect)> {
    let order = reading_order(cells);
    if order.is_empty() || area.height == 0 {
        return Vec::new();
    }
    // Each collapsed widget needs a summary line + a rule line.
    let collapsed = u16::try_from(order.len().saturating_sub(1)).unwrap_or(u16::MAX);
    let mut collapsed_h = 2u16;
    if collapsed.saturating_mul(collapsed_h) + 3 > area.height {
        collapsed_h = 1;
    }
    let max_collapsed = area.height.saturating_sub(3) / collapsed_h.max(1);
    let mut out = Vec::new();
    let mut y = area.y;
    let mut shown_collapsed = 0u16;
    let focus_h = area
        .height
        .saturating_sub(collapsed.min(max_collapsed) * collapsed_h);
    for i in order {
        if i == focused {
            out.push((i, Rect::new(area.x, y, area.width, focus_h)));
            y += focus_h;
        } else if shown_collapsed < max_collapsed {
            out.push((i, Rect::new(area.x, y, area.width, collapsed_h)));
            y += collapsed_h;
            shown_collapsed += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_home() -> Vec<Cell> {
        vec![
            Cell::new(0, 0, 8, 4),
            Cell::new(8, 0, 4, 8),
            Cell::new(0, 4, 8, 6),
            Cell::new(0, 10, 6, 6),
            Cell::new(6, 10, 6, 6),
        ]
    }

    #[test]
    fn sanitize_clamps_into_twelve_columns() {
        assert_eq!(Cell::new(10, 0, 6, 2).sanitized(), Cell::new(6, 0, 6, 2));
        assert_eq!(Cell::new(0, 0, 0, 0).sanitized(), Cell::new(0, 0, 1, 1));
        assert_eq!(Cell::new(3, 1, 40, 2).sanitized(), Cell::new(0, 1, 12, 2));
    }

    #[test]
    fn wide_grid_tiles_area_exactly_without_overlap() {
        let area = Rect::new(10, 2, 120, 32);
        let rects = layout_grid(&default_home(), area, 0);
        // brief: cols 0..8 of 120 -> 80 wide, rows 0..4 of 16 -> 8 tall.
        assert_eq!(rects[0], Rect::new(10, 2, 80, 8));
        assert_eq!(rects[1], Rect::new(90, 2, 40, 16));
        assert_eq!(rects[2], Rect::new(10, 10, 80, 12));
        assert_eq!(rects[3], Rect::new(10, 22, 60, 12));
        assert_eq!(rects[4], Rect::new(70, 22, 60, 12));
        for (i, a) in rects.iter().enumerate() {
            for b in rects.iter().skip(i + 1) {
                assert!(!a.intersects(*b), "{a:?} overlaps {b:?}");
            }
            assert!(area.contains(a.as_position()));
        }
        let covered: u32 = rects.iter().map(|r| r.area()).sum();
        // Only the gap under the agenda (cols 8..12, rows 8..10 -> 40 x 4 cells) stays empty.
        assert_eq!(covered, area.area() - 40 * 4);
    }

    #[test]
    fn gap_shrinks_inner_edges_only() {
        let area = Rect::new(0, 0, 120, 32);
        let rects = layout_grid(&default_home(), area, 1);
        assert_eq!(rects[0].width, 79);
        assert_eq!(rects[1].width, 40, "right edge keeps full width");
        assert_eq!(rects[4].height, 12, "bottom edge keeps full height");
        assert_eq!(rects[2].height, 11, "inner edge loses one row");
    }

    #[test]
    fn two_column_reflow_balances_columns_and_spans_full_width_widgets() {
        let cells = two_column_cells(&default_home());
        assert_eq!(cells[0], Cell::new(0, 0, 6, 4));
        assert_eq!(cells[1], Cell::new(6, 0, 6, 8));
        assert_eq!(cells[2], Cell::new(0, 4, 6, 6));
        assert_eq!(cells[3], Cell::new(6, 8, 6, 6));
        assert_eq!(cells[4], Cell::new(0, 10, 6, 6));
        let news = vec![
            Cell::new(0, 0, 12, 4),
            Cell::new(0, 4, 6, 8),
            Cell::new(6, 4, 6, 8),
            Cell::new(0, 12, 12, 6),
        ];
        let reflow = two_column_cells(&news);
        assert_eq!(reflow[0], Cell::new(0, 0, 12, 4));
        assert_eq!(reflow[3], Cell::new(0, 12, 12, 6));
        for set in [&cells, &reflow] {
            for (i, a) in set.iter().enumerate() {
                for b in set.iter().skip(i + 1) {
                    assert!(!a.overlaps(*b));
                }
            }
        }
    }

    #[test]
    fn narrow_80x24_stacks_one_column_with_focused_widget_expanded() {
        let area = Rect::new(6, 3, 74, 18);
        let stack = narrow_stack(&default_home(), 2, area);
        assert_eq!(stack.len(), 5);
        let order: Vec<usize> = stack.iter().map(|(i, _)| *i).collect();
        assert_eq!(order, vec![0, 1, 2, 3, 4]);
        let focused = stack.iter().find(|(i, _)| *i == 2).unwrap().1;
        assert_eq!(focused.height, 18 - 4 * 2);
        let total: u16 = stack.iter().map(|(_, r)| r.height).sum();
        assert_eq!(total, area.height);
        assert!(stack.iter().all(|(_, r)| r.width == 74));
    }

    #[test]
    fn narrow_stack_degrades_on_tiny_heights() {
        let cells: Vec<Cell> = (0..10).map(|i| Cell::new(0, i * 2, 12, 2)).collect();
        let stack = narrow_stack(&cells, 0, Rect::new(0, 0, 60, 8));
        let total: u16 = stack.iter().map(|(_, r)| r.height).sum();
        assert!(total <= 8);
        assert!(stack.iter().any(|(i, r)| *i == 0 && r.height >= 3));
    }

    #[test]
    fn placement_rejects_overlap_and_out_of_grid() {
        let cells = default_home();
        assert!(
            !can_place(&cells, Some(0), Cell::new(1, 0, 8, 4)),
            "hits agenda"
        );
        assert!(can_place(&cells, Some(1), Cell::new(8, 1, 4, 8)));
        assert!(
            !can_place(&cells, Some(1), Cell::new(9, 0, 4, 8)),
            "leaves grid"
        );
        assert_eq!(find_free_slot(&cells, 4, 4), Some(Cell::new(0, 16, 4, 4)));
        assert_eq!(find_free_slot(&[], 4, 4), Some(Cell::new(0, 0, 4, 4)));
    }

    #[test]
    fn full_page_has_no_free_slot_instead_of_overlapping() {
        let full = vec![Cell::new(0, 0, GRID_COLS, MAX_GRID_ROWS)];
        assert_eq!(find_free_slot(&full, 4, 4), None);
        assert_eq!(find_free_slot(&full, 1, 1), None);
        // Only a 2x2 hole left at the very bottom-right: a 4x4 add is refused, a 2x2 fits.
        let holey = vec![
            Cell::new(0, 0, GRID_COLS, MAX_GRID_ROWS - 2),
            Cell::new(0, MAX_GRID_ROWS - 2, GRID_COLS - 2, 2),
        ];
        assert_eq!(find_free_slot(&holey, 4, 4), None);
        assert_eq!(
            find_free_slot(&holey, 2, 2),
            Some(Cell::new(GRID_COLS - 2, MAX_GRID_ROWS - 2, 2, 2))
        );
    }

    #[test]
    fn reading_order_sorts_by_row_then_col() {
        let cells = vec![
            Cell::new(6, 2, 6, 2),
            Cell::new(0, 2, 6, 2),
            Cell::new(0, 0, 12, 2),
        ];
        assert_eq!(reading_order(&cells), vec![2, 1, 0]);
    }
}
