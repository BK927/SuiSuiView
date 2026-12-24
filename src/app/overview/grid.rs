//! Geometry of the overview grid: fixed-size cells in rows, centred in the
//! available width. Only rows the scroll viewport can see are laid out or
//! requested, so a book with thousands of pages costs what one screen costs.

use egui::{Pos2, Rect, Vec2};
use std::ops::Range;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::app) struct GridLayout {
    pub(in crate::app) columns: usize,
    pub(in crate::app) cell: Vec2,
    pub(in crate::app) gap: f32,
    /// Left inset that centres the used width.
    pub(in crate::app) inset_x: f32,
    /// Right-to-left books fill each row from the right, like their spreads.
    pub(in crate::app) mirrored: bool,
}

/// A keyboard move inside the grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum GridStep {
    Left,
    Right,
    Up,
    Down,
    PageUp,
    PageDown,
    First,
    Last,
}

impl GridLayout {
    pub(in crate::app) fn new(available_width: f32, cell: Vec2, gap: f32, mirrored: bool) -> Self {
        let available_width = available_width.max(cell.x);
        let columns = (((available_width + gap) / (cell.x + gap)).floor() as usize).max(1);
        let used = columns as f32 * cell.x + (columns - 1) as f32 * gap;
        Self {
            columns,
            cell,
            gap,
            inset_x: ((available_width - used) * 0.5).max(0.0),
            mirrored,
        }
    }

    pub(in crate::app) fn rows(&self, count: usize) -> usize {
        count.div_ceil(self.columns)
    }

    pub(in crate::app) fn row_pitch(&self) -> f32 {
        self.cell.y + self.gap
    }

    pub(in crate::app) fn content_height(&self, count: usize) -> f32 {
        let rows = self.rows(count);
        if rows == 0 {
            0.0
        } else {
            rows as f32 * self.row_pitch() - self.gap
        }
    }

    /// The cell of `index`, relative to the content's top-left corner.
    pub(in crate::app) fn cell_rect(&self, index: usize) -> Rect {
        let row = index / self.columns;
        let mut column = index % self.columns;
        if self.mirrored {
            column = self.columns - 1 - column;
        }
        let min = Pos2::new(
            self.inset_x + column as f32 * (self.cell.x + self.gap),
            row as f32 * self.row_pitch(),
        );
        Rect::from_min_size(min, self.cell)
    }

    /// Items whose rows meet the vertical span `[top, bottom)` of the content,
    /// widened by `overscan` rows on each side.
    pub(in crate::app) fn visible_items(
        &self,
        count: usize,
        top: f32,
        bottom: f32,
        overscan: usize,
    ) -> Range<usize> {
        if count == 0 || bottom <= top {
            return 0..0;
        }
        let pitch = self.row_pitch();
        let first_row = ((top.max(0.0) / pitch).floor() as usize).saturating_sub(overscan);
        let last_row = ((bottom.max(0.0) / pitch).ceil() as usize).saturating_add(overscan);
        let start = (first_row * self.columns).min(count);
        let end = (last_row * self.columns).min(count);
        start..end
    }

    /// Rows a page-up or page-down moves for a viewport of `viewport_height`.
    pub(in crate::app) fn rows_per_page(&self, viewport_height: f32) -> usize {
        ((viewport_height / self.row_pitch()).floor() as usize).max(1)
    }

    /// Where `step` moves the selection from `index`. Left and right follow
    /// the screen, so they swap meaning in a mirrored grid.
    pub(in crate::app) fn step(
        &self,
        index: usize,
        count: usize,
        step: GridStep,
        page_rows: usize,
    ) -> usize {
        if count == 0 {
            return 0;
        }
        let last = count - 1;
        let index = index.min(last);
        let columns = self.columns;
        let (backward, forward) = match self.mirrored {
            false => (GridStep::Left, GridStep::Right),
            true => (GridStep::Right, GridStep::Left),
        };
        match step {
            s if s == backward => index.saturating_sub(1),
            s if s == forward => (index + 1).min(last),
            GridStep::Up => index.checked_sub(columns).unwrap_or(index),
            GridStep::Down => {
                if index + columns <= last {
                    index + columns
                } else if index / columns < last / columns {
                    // The last row is short: land on its last cell.
                    last
                } else {
                    index
                }
            }
            GridStep::PageUp => index.saturating_sub(columns * page_rows.max(1)),
            GridStep::PageDown => (index + columns * page_rows.max(1)).min(last),
            GridStep::First => 0,
            GridStep::Last => last,
            GridStep::Left | GridStep::Right => index,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{GridLayout, GridStep};
    use egui::vec2;

    fn grid(width: f32, mirrored: bool) -> GridLayout {
        // Cells 100x150 with a 10-point gap: a pitch of 110 across, 160 down.
        GridLayout::new(width, vec2(100.0, 150.0), 10.0, mirrored)
    }

    #[test]
    fn columns_fit_the_width_and_the_grid_is_centred() {
        let layout = grid(560.0, false);
        // 5 * 100 + 4 * 10 = 540 fits, 6 columns would need 650.
        assert_eq!(layout.columns, 5);
        assert_eq!(layout.inset_x, 10.0);
        assert_eq!(grid(50.0, false).columns, 1);
        assert_eq!(grid(0.0, false).columns, 1);
    }

    #[test]
    fn content_height_counts_rows_without_a_trailing_gap() {
        let layout = grid(560.0, false);
        assert_eq!(layout.rows(0), 0);
        assert_eq!(layout.content_height(0), 0.0);
        assert_eq!(layout.rows(11), 3);
        assert_eq!(layout.content_height(11), 3.0 * 160.0 - 10.0);
    }

    #[test]
    fn cells_fill_rows_left_to_right_or_mirrored() {
        let layout = grid(560.0, false);
        let rect = layout.cell_rect(6);
        assert_eq!((rect.left(), rect.top()), (10.0 + 110.0, 160.0));
        let mirrored = grid(560.0, true);
        assert_eq!(mirrored.cell_rect(0).left(), 10.0 + 4.0 * 110.0);
        assert_eq!(mirrored.cell_rect(4).left(), 10.0);
    }

    #[test]
    fn only_rows_in_the_viewport_plus_overscan_are_visible() {
        let layout = grid(560.0, false);
        // Rows 3..=5 meet [500, 900): 500/160 = 3.1, 900/160 = 5.6.
        assert_eq!(layout.visible_items(1000, 500.0, 900.0, 0), 15..30);
        assert_eq!(layout.visible_items(1000, 500.0, 900.0, 1), 10..35);
        // Clamped at both ends.
        assert_eq!(layout.visible_items(12, 0.0, 10_000.0, 2), 0..12);
        assert_eq!(layout.visible_items(0, 0.0, 900.0, 1), 0..0);
        assert_eq!(layout.visible_items(1000, 300.0, 300.0, 1), 0..0);
    }

    #[test]
    fn a_page_of_rows_is_what_the_viewport_holds() {
        let layout = grid(560.0, false);
        assert_eq!(layout.rows_per_page(600.0), 3);
        assert_eq!(layout.rows_per_page(10.0), 1);
    }

    #[test]
    fn keyboard_steps_stay_inside_the_grid() {
        let layout = grid(560.0, false);
        let count = 12; // rows of 5, 5 and 2
        assert_eq!(layout.step(0, count, GridStep::Left, 2), 0);
        assert_eq!(layout.step(0, count, GridStep::Right, 2), 1);
        assert_eq!(layout.step(11, count, GridStep::Right, 2), 11);
        assert_eq!(layout.step(7, count, GridStep::Down, 2), 11);
        assert_eq!(layout.step(3, count, GridStep::Down, 2), 8);
        assert_eq!(layout.step(11, count, GridStep::Down, 2), 11);
        assert_eq!(layout.step(3, count, GridStep::Up, 2), 3);
        assert_eq!(layout.step(8, count, GridStep::Up, 2), 3);
        assert_eq!(layout.step(1, count, GridStep::PageDown, 2), 11);
        assert_eq!(layout.step(11, count, GridStep::PageUp, 2), 1);
        assert_eq!(layout.step(6, count, GridStep::First, 2), 0);
        assert_eq!(layout.step(6, count, GridStep::Last, 2), 11);
        assert_eq!(layout.step(0, 0, GridStep::Last, 2), 0);
    }

    #[test]
    fn mirrored_grids_swap_left_and_right() {
        let layout = grid(560.0, true);
        assert_eq!(layout.step(3, 12, GridStep::Left, 1), 4);
        assert_eq!(layout.step(3, 12, GridStep::Right, 1), 2);
    }
}
