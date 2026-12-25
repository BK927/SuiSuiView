//! Pictures in their own shape, in rows that fill the width.

use crate::app::overview::grid::GridStep;
use egui::{pos2, vec2, Rect};
use std::ops::Range;

const ROW_HEIGHT: f32 = 300.0;
const GAP: f32 = 10.0;
/// Width for a height of 1. Narrower pictures are cut like the covers of long
/// strips, wider ones would leave no room for others.
const SHAPES: std::ops::RangeInclusive<f32> = 0.54..=3.0;
/// What a picture of unknown size is taken for: a comic page.
const UNKNOWN: f32 = 0.7;

pub(super) struct GalleryLayout {
    cells: Vec<Rect>,
    rows: Vec<Range<usize>>,
}

impl GalleryLayout {
    pub(super) fn new(width: f32, sizes: impl Iterator<Item = Option<[u32; 2]>>) -> Self {
        let shapes: Vec<f32> = sizes
            .map(|size| {
                let shape = size.map_or(UNKNOWN, |[width, height]| width as f32 / height as f32);
                shape.clamp(*SHAPES.start(), *SHAPES.end())
            })
            .collect();
        let mut layout = Self {
            cells: Vec::with_capacity(shapes.len()),
            rows: Vec::new(),
        };
        let (mut start, mut sum, mut top) = (0, 0.0, 0.0);
        for (index, shape) in shapes.iter().enumerate() {
            sum += shape;
            let gaps = GAP * (index - start) as f32;
            let filling = ((width - gaps) / sum).max(1.0);
            let last = index + 1 == shapes.len();
            if filling > ROW_HEIGHT && !last {
                continue;
            }
            // The last row keeps the usual height and may end early.
            let height = filling.min(ROW_HEIGHT);
            let mut left = 0.0;
            for shape in &shapes[start..=index] {
                let size = vec2(height * shape, height);
                layout
                    .cells
                    .push(Rect::from_min_size(pos2(left, top), size));
                left += size.x + GAP;
            }
            layout.rows.push(start..index + 1);
            (start, sum) = (index + 1, 0.0);
            top += height + GAP;
        }
        layout
    }

    pub(super) fn content_height(&self) -> f32 {
        self.cells.last().map_or(0.0, |cell| cell.bottom())
    }

    pub(super) fn cell_rect(&self, index: usize) -> Rect {
        self.cells[index]
    }

    /// Items whose rows meet the span, with one more row on each side.
    pub(super) fn visible_items(&self, top: f32, bottom: f32) -> Range<usize> {
        let span = |row: &Range<usize>| {
            let cell = self.cells[row.start];
            (cell.top() - ROW_HEIGHT, cell.bottom() + ROW_HEIGHT)
        };
        let mut seen = self
            .rows
            .iter()
            .filter(|&row| span(row).0 < bottom && span(row).1 > top);
        let Some(first) = seen.next() else {
            return 0..0;
        };
        first.start..seen.next_back().unwrap_or(first).end
    }

    pub(super) fn step(&self, index: usize, step: GridStep, page: f32) -> usize {
        let Some(last) = self.cells.len().checked_sub(1) else {
            return 0;
        };
        let index = index.min(last);
        let from = self.cells[index];
        match step {
            GridStep::Left => index.saturating_sub(1),
            GridStep::Right => (index + 1).min(last),
            GridStep::Up => self.nearest(from, from.top() - GAP * 1.5),
            GridStep::Down => self.nearest(from, from.bottom() + GAP * 1.5),
            GridStep::PageUp => self.nearest(from, from.center().y - page),
            GridStep::PageDown => self.nearest(from, from.center().y + page),
            GridStep::First => 0,
            GridStep::Last => last,
        }
    }

    /// The picture of the row at `y` that stands closest below or above `from`.
    fn nearest(&self, from: Rect, y: f32) -> usize {
        let row = self
            .rows
            .iter()
            .find(|row| self.cells[row.start].bottom() + GAP * 0.5 >= y)
            .or_else(|| self.rows.last());
        let away = |index: &usize| (self.cells[*index].center().x - from.center().x).abs();
        row.and_then(|row| row.clone().min_by(|a, b| away(a).total_cmp(&away(b))))
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(count: usize) -> GalleryLayout {
        let sizes = [[1500, 1000], [700, 1000], [1000, 1000]];
        GalleryLayout::new(1000.0, (0..count).map(|index| Some(sizes[index % 3])))
    }

    #[test]
    fn full_rows_reach_both_edges_and_the_last_keeps_its_height() {
        let layout = layout(10);
        for row in &layout.rows[..layout.rows.len() - 1] {
            assert_eq!(layout.cells[row.start].left(), 0.0);
            assert!((layout.cells[row.end - 1].right() - 1000.0).abs() < 0.1);
            assert!(layout.cells[row.start].height() <= ROW_HEIGHT);
        }
        let last = layout.cells.last().unwrap();
        assert!(last.height() <= ROW_HEIGHT && last.right() <= 1000.1);
        assert_eq!(layout.content_height(), last.bottom());
        assert_eq!(
            layout.rows.iter().map(|row| row.len()).sum::<usize>(),
            10,
            "every picture has a place"
        );
    }

    #[test]
    fn extreme_and_unknown_shapes_still_get_a_place() {
        let sizes = [Some([1, 90_000]), None, Some([90_000, 1])];
        let layout = GalleryLayout::new(320.0, sizes.into_iter());
        assert_eq!(layout.cells.len(), 3);
        for cell in &layout.cells {
            assert!(cell.width() > 1.0 && cell.right() <= 320.1, "{cell:?}");
        }
        assert_eq!(
            GalleryLayout::new(320.0, std::iter::empty()).content_height(),
            0.0
        );
    }

    #[test]
    fn keys_move_between_rows_to_what_stands_closest() {
        let layout = layout(10);
        let down = layout.step(0, GridStep::Down, 600.0);
        assert_eq!(down, layout.rows[1].start);
        assert_eq!(layout.step(down, GridStep::Up, 600.0), 0);
        assert_eq!(layout.step(0, GridStep::Up, 600.0), 0);
        assert_eq!(layout.step(9, GridStep::Right, 600.0), 9);
        let last_row = layout.rows.last().unwrap().clone();
        assert!(last_row.contains(&layout.step(9, GridStep::Down, 600.0)));
        assert!(last_row.contains(&layout.step(0, GridStep::PageDown, 9000.0)));
    }

    #[test]
    fn only_rows_near_the_view_are_laid_out() {
        let layout = layout(300);
        assert_eq!(layout.visible_items(0.0, 100.0).start, 0);
        let middle = layout.visible_items(5000.0, 5800.0);
        assert!(middle.start > 0 && middle.end < 300 && middle.len() < 30);
        assert_eq!(layout.visible_items(1.0e6, 1.1e6), 0..0);
    }
}
