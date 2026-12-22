use crate::theme::theme;
use gpui::{
    canvas, div, font, prelude::*, px, rgb, AnyElement, Bounds, ClipboardItem, FontWeight,
    HighlightStyle, MouseButton, Pixels, Point, StyledText, TextLayout,
};
use remuda_client_core::preview::{CaptureFailure, PreviewFrame};
use remuda_core::protocol::StyledRun;
use remuda_core::session::agent::{Color, Size, StyledCell};
use serde::{Deserialize, Serialize};
use std::{
    cell::{Cell, RefCell},
    ops::Range,
    rc::Rc,
};
use unicode_segmentation::UnicodeSegmentation;

pub(crate) fn styled(frame: PreviewFrame) -> Result<Screen, CaptureFailure> {
    let mut screen = Screen::from_cells(frame.cells).map_err(|_| CaptureFailure::TooLarge)?;
    if screen.text.len() > 65_536 {
        return Err(CaptureFailure::TooLarge);
    }
    screen.scrollback_len = frame.scrollback_len;
    screen.wrapped = frame.wrapped;
    Ok(screen)
}

pub(crate) type LinkHandler = Rc<dyn Fn(&str, &mut gpui::Window, &mut gpui::App)>;

const FONT_SIZE: f32 = 13.;
const LINE_HEIGHT: f32 = 17.;
#[cfg(any(target_os = "ios", target_os = "android"))]
use crate::platform::mobile_font::terminal_font;

#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn terminal_font() -> &'static str {
    if cfg!(windows) {
        "Consolas"
    } else {
        "Menlo"
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Screen {
    pub text: String,
    #[serde(default)]
    pub resize_refused: bool,
    #[serde(default)]
    pub scrollback_len: usize,
    /// The child asked for mouse reports, so the wheel belongs to it.
    #[serde(default)]
    pub mouse_reporting: bool,
    pub rows: Vec<Vec<StyledRun>>,
    #[serde(default)]
    pub wrapped: Vec<bool>,
}

#[cfg(test)]
impl From<&str> for Screen {
    fn from(text: &str) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }
}

impl Screen {
    pub(crate) fn from_cells(mut cells: Vec<Vec<StyledCell>>) -> Result<Self, String> {
        let mut text = String::new();
        let mut rows = Vec::with_capacity(cells.len());
        for row in &mut cells {
            for cell in row.iter_mut() {
                cell.text.retain(|ch| {
                    !ch.is_control()
                        && !remuda_core::protocol::is_secret_prompt_format_or_separator(ch)
                });
                if text.len() + cell.text.len() >= 65_536 {
                    return Err("too large".into());
                }
                text.push_str(&cell.text);
            }
            text.push('\n');
            rows.push(remuda_core::protocol::collapse_runs(row));
        }
        Ok(Self {
            text,
            rows,
            ..Self::default()
        })
    }

    #[cfg(any(target_os = "ios", target_os = "android", test))]
    pub(crate) fn reflow(&self, columns: usize) -> Self {
        let columns = columns.max(2);
        let mut reflowed = Self {
            text: self.text.clone(),
            resize_refused: self.resize_refused,
            scrollback_len: self.scrollback_len,
            mouse_reporting: self.mouse_reporting,
            ..Self::default()
        };
        let mut row = Vec::new();
        let mut used = 0;
        for (index, source) in self.rows.iter().enumerate() {
            let wraps = self.wrapped.get(index).copied().unwrap_or(false);
            let (body, tail) = if wraps {
                (source.as_slice(), None)
            } else {
                // The host fills its grid with spaces. At a hard break, unused
                // columns must not occupy additional rows in a narrower pane.
                source
                    .iter()
                    .enumerate()
                    .rev()
                    .find_map(|(index, run)| {
                        let text = without_unstyled_padding(run);
                        (!text.is_empty()).then_some((&source[..index], Some((run, text))))
                    })
                    .unwrap_or_default()
            };
            for (run, text) in body.iter().map(|run| (run, run.text.as_str())).chain(tail) {
                let width = if run.wide { 2 } else { 1 };
                let mut start = 0;
                for (offset, _) in text.grapheme_indices(true) {
                    if used + width > columns {
                        push_run_fragment(&mut row, run, start..offset);
                        reflowed.rows.push(std::mem::take(&mut row));
                        reflowed.wrapped.push(true);
                        start = offset;
                        used = 0;
                    }
                    used += width;
                }
                push_run_fragment(&mut row, run, start..text.len());
            }
            if !wraps || index + 1 == self.rows.len() {
                reflowed.rows.push(std::mem::take(&mut row));
                reflowed.wrapped.push(false);
                used = 0;
            }
        }
        reflowed
    }

    pub(crate) fn view(&self, selection: &TextSelection, open: Option<LinkHandler>) -> AnyElement {
        let line_height = LINE_HEIGHT;
        let snapshot = selection.0.borrow();
        let frame = snapshot
            .as_ref()
            .filter(|selected| selected.dragging)
            .map_or(self, |selected| &selected.frame);
        let selected = snapshot
            .as_ref()
            .filter(|selected| selected.matches_frame(frame))
            .map(SelectionRange::ordered);
        let body = div()
            .id("selectable-terminal")
            .debug_selector(|| "selectable-terminal".into())
            .relative()
            .font_family(terminal_font())
            .text_size(px(FONT_SIZE))
            .line_height(px(line_height))
            .text_color(rgb(theme().fg))
            .bg(rgb(theme().bg))
            .whitespace_nowrap()
            .min_w_full();
        if frame.rows.is_empty() {
            return body.child(frame.text.clone()).into_any_element();
        }
        let bounds = Rc::new(Cell::new(None));
        let rendered_bounds = bounds.clone();
        let mut hit_rows = Vec::with_capacity(frame.rows.len());
        let rendered = frame
            .rows
            .iter()
            .enumerate()
            .map(|(row_index, row)| {
                let mut hit_runs = Vec::with_capacity(row.len());
                let mut offset = 0;
                let elements = row
                    .iter()
                    .enumerate()
                    .filter(|(_, run)| !run.text.is_empty())
                    .map(|(run_index, run)| {
                        let range = offset..offset + run.text.len();
                        offset = range.end;
                        let highlight = selected.and_then(|(start, end)| {
                            row_selection(start, end, row_index, range.clone())
                        });
                        let link = open.as_ref().map(|open| (open, selection));
                        let (element, layout) =
                            render_run(run, range.start, highlight, link, (row_index, run_index));
                        hit_runs.push(layout);
                        element
                    })
                    .collect::<Vec<_>>();
                hit_rows.push(hit_runs);
                div().flex().h(px(line_height)).children(elements)
            })
            .collect::<Vec<_>>();
        let layout = Rc::new(HitLayout {
            bounds,
            rows: hit_rows,
            line_height,
        });
        let frame = frame.clone();
        let start_selection = selection.clone();
        let move_selection = selection.clone();
        let end_selection = selection.clone();
        let outside_selection = selection.clone();
        let start_layout = layout.clone();
        let move_layout = layout.clone();
        let end_layout = layout.clone();
        body.child(
            canvas(
                move |bounds, _, _| rendered_bounds.set(Some(bounds)),
                |_, _, _, _| {},
            )
            .absolute()
            .size_full()
            .top_0()
            .left_0(),
        )
        .children(rendered)
        .on_mouse_down(MouseButton::Left, move |event, window, _| {
            start_selection.start(
                frame.clone(),
                start_layout.hit(event.position),
                event.position,
            );
            window.refresh();
        })
        .on_mouse_move(move |event, window, _| {
            if event.dragging()
                && move_selection.advance(move_layout.hit(event.position), event.position)
            {
                window.refresh();
            }
        })
        .on_mouse_up(MouseButton::Left, move |event, window, _| {
            if end_selection.finish(end_layout.hit(event.position), event.position) {
                window.refresh();
            }
        })
        .on_mouse_up_out(MouseButton::Left, move |event, window, _| {
            if outside_selection.finish(layout.hit(event.position), event.position) {
                window.refresh();
            }
        })
        .into_any_element()
    }
}

#[cfg(any(target_os = "ios", target_os = "android", test))]
fn without_unstyled_padding(run: &StyledRun) -> &str {
    if run.fg == Color::Default
        && run.bg == Color::Default
        && run.hyperlink.is_none()
        && !run.bold
        && !run.dim
        && !run.italic
        && !run.underline
        && !run.inverse
        && !run.wide
    {
        run.text.trim_end_matches(' ')
    } else {
        &run.text
    }
}

#[cfg(any(target_os = "ios", target_os = "android", test))]
fn push_run_fragment(row: &mut Vec<StyledRun>, run: &StyledRun, range: Range<usize>) {
    if !range.is_empty() {
        let mut fragment = run.clone();
        fragment.text = run.text[range].to_owned();
        row.push(fragment);
    }
}

/// Foreground and background of a run. Faint text keeps its hue and moves
/// toward the background, so a suggestion reads apart from typed text.
fn run_colors(run: &StyledRun) -> (u32, u32) {
    let (fg, bg) = if run.inverse {
        (color(run.bg, theme().bg), color(run.fg, theme().fg))
    } else {
        (color(run.fg, theme().fg), color(run.bg, theme().bg))
    };
    if !run.dim {
        return (fg, bg);
    }
    let channel = |shift: u32| {
        let (fg, bg) = ((fg >> shift) & 0xff, (bg >> shift) & 0xff);
        ((fg * 3 + bg * 2) / 5) << shift
    };
    (channel(16) | channel(8) | channel(0), bg)
}

fn render_run(
    run: &StyledRun,
    start: usize,
    selected: Option<Range<usize>>,
    link: Option<(&LinkHandler, &TextSelection)>,
    (row_index, run_index): (usize, usize),
) -> (AnyElement, HitRun) {
    let (fg, bg) = run_colors(run);
    let text = StyledText::new(run.text.clone()).with_highlights(selected.map(|range| {
        (
            range,
            HighlightStyle {
                background_color: Some(rgb(theme().selection).into()),
                color: Some(rgb(theme().on_selection).into()),
                ..HighlightStyle::default()
            },
        )
    }));
    let hit_run = HitRun {
        start,
        graphemes: run
            .text
            .grapheme_indices(true)
            .map(|(byte, _)| byte)
            .chain(std::iter::once(run.text.len()))
            .collect(),
        layout: text.layout().clone(),
    };
    let element = div()
        .flex_none()
        .text_color(rgb(fg))
        .bg(rgb(bg))
        .when(run.bold, |d| d.font_weight(FontWeight::BOLD))
        .when(run.italic, |d| d.italic())
        .when(run.underline, |d| d.underline())
        .child(text);
    let element = match (link, run.hyperlink.as_deref()) {
        (Some((open, selection)), Some(uri))
            if remuda_client_core::terminal_links::Target::parse(uri).is_some() =>
        {
            let open = open.clone();
            let selection = selection.clone();
            let uri = uri.to_owned();
            element
                .id(gpui::SharedString::from(format!(
                    "terminal-link-{row_index}-{run_index}"
                )))
                .debug_selector(|| format!("terminal-link-{row_index}-{run_index}"))
                .cursor_pointer()
                .underline()
                .when(
                    !run.inverse && run.fg == Color::Default && run.bg == Color::Default,
                    |d| d.text_color(rgb(theme().link)),
                )
                .on_click(move |event, window, cx| {
                    cx.stop_propagation();
                    let moved = matches!(event, gpui::ClickEvent::Mouse(click)
                        if dragged(click.down.position, click.up.position) || selection.did_drag());
                    if !moved {
                        open(&uri, window, cx);
                    }
                })
                .into_any_element()
        }
        _ => element.into_any_element(),
    };
    (element, hit_run)
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
struct TextPoint {
    row: usize,
    byte: usize,
}

struct HitRun {
    start: usize,
    graphemes: Vec<usize>,
    layout: TextLayout,
}

struct HitLayout {
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    rows: Vec<Vec<HitRun>>,
    line_height: f32,
}

impl HitLayout {
    fn hit(&self, position: Point<Pixels>) -> TextPoint {
        let top = self.bounds.get().map_or(px(0.), |bounds| bounds.top());
        let row =
            ((f32::from(position.y - top) / self.line_height) as usize).min(self.rows.len() - 1);
        let byte = self.rows[row]
            .iter()
            .flat_map(|run| {
                run.graphemes.iter().filter_map(|&byte| {
                    let point = run.layout.position_for_index(byte)?;
                    Some((run.start + byte, f32::from(point.x - position.x).abs()))
                })
            })
            .min_by(|left, right| left.1.total_cmp(&right.1))
            .map_or(0, |(byte, _)| byte);
        TextPoint { row, byte }
    }
}

fn copy_modifiers(modifiers: gpui::Modifiers) -> bool {
    !modifiers.alt
        && (modifiers.platform || (modifiers.control && (cfg!(windows) || modifiers.shift)))
}

fn dragged(start: Point<Pixels>, now: Point<Pixels>) -> bool {
    let delta = now - start;
    f32::from(delta.x).abs().max(f32::from(delta.y).abs()) >= 3.
}

struct SelectionRange {
    frame: Screen,
    start: TextPoint,
    end: TextPoint,
    origin: Point<Pixels>,
    dragging: bool,
    moved: bool,
}

impl SelectionRange {
    fn ordered(&self) -> (TextPoint, TextPoint) {
        (self.start.min(self.end), self.start.max(self.end))
    }

    fn matches_frame(&self, frame: &Screen) -> bool {
        let (start, end) = self.ordered();
        let range = start.row..=end.row;
        self.frame.rows.get(range.clone()) == frame.rows.get(range.clone())
            && self.frame.wrapped.get(range.clone()) == frame.wrapped.get(range)
    }

    fn text(&self) -> Option<String> {
        let (start, end) = self.ordered();
        if start == end {
            return None;
        }
        let mut text = String::new();
        for row_index in start.row..=end.row {
            let mut row = String::new();
            let mut offset = 0;
            for run in &self.frame.rows[row_index] {
                let range = offset..offset + run.text.len();
                offset = range.end;
                if let Some(bytes) = row_selection(start, end, row_index, range) {
                    row.push_str(&run.text[bytes]);
                }
            }
            if row_index != end.row {
                text.push_str(row.trim_end());
                if !self.frame.wrapped.get(row_index).copied().unwrap_or(false) {
                    text.push('\n');
                }
            } else {
                text.push_str(&row);
            }
        }
        Some(text)
    }
}

fn row_selection(
    start: TextPoint,
    end: TextPoint,
    row: usize,
    run: Range<usize>,
) -> Option<Range<usize>> {
    if !(start.row..=end.row).contains(&row) {
        return None;
    }
    let first = if row == start.row {
        start.byte.max(run.start)
    } else {
        run.start
    };
    let last = if row == end.row {
        end.byte.min(run.end)
    } else {
        run.end
    };
    (first < last).then(|| first - run.start..last - run.start)
}

#[derive(Clone, Default)]
pub(crate) struct TextSelection(Rc<RefCell<Option<SelectionRange>>>);

impl TextSelection {
    pub(crate) fn clear(&self) {
        self.0.borrow_mut().take();
    }

    pub(crate) fn copy(
        &self,
        key: &gpui::Keystroke,
        frame: Option<&Screen>,
        cx: &mut gpui::App,
    ) -> bool {
        let mods = key.modifiers;
        if key.key != "c" || !copy_modifiers(mods) {
            return false;
        }
        let snapshot = self.0.borrow();
        let selected = snapshot
            .as_ref()
            .filter(|selected| frame.is_some_and(|frame| selected.matches_frame(frame)));
        if let Some(text) = selected.and_then(SelectionRange::text) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            return true;
        }
        false
    }

    fn start(&self, frame: Screen, start: TextPoint, origin: Point<Pixels>) {
        *self.0.borrow_mut() = Some(SelectionRange {
            frame,
            start,
            end: start,
            origin,
            dragging: true,
            moved: false,
        });
    }

    fn advance(&self, end: TextPoint, at: Point<Pixels>) -> bool {
        let mut selection = self.0.borrow_mut();
        let Some(current) = selection.as_mut().filter(|s| s.dragging) else {
            return false;
        };
        current.moved |= dragged(current.origin, at);
        current.moved && std::mem::replace(&mut current.end, end) != end
    }

    fn finish(&self, end: TextPoint, at: Point<Pixels>) -> bool {
        self.advance(end, at);
        let mut selection = self.0.borrow_mut();
        if let Some(current) = selection.as_mut().filter(|s| s.dragging) {
            current.dragging = false;
            return true;
        }
        false
    }

    fn did_drag(&self) -> bool {
        self.0.borrow().as_ref().is_some_and(|s| s.moved)
    }
}

#[derive(Default)]
pub(crate) struct HistoryScroll {
    pub offset: usize,
    fraction: f32,
}

impl HistoryScroll {
    pub(crate) fn wheel_lines(&mut self, delta: gpui::ScrollDelta) -> isize {
        let lines = f32::from(delta.pixel_delta(px(LINE_HEIGHT)).y) / LINE_HEIGHT;
        self.fraction += lines;
        let whole = self.fraction.trunc() as isize;
        self.fraction -= whole as f32;
        whole
    }

    pub(crate) fn shift(&mut self, whole: isize, limit: usize) -> bool {
        let next =
            remuda_client_core::terminal_mouse::scroll_offset(self.offset, whole, limit).min(limit);
        std::mem::replace(&mut self.offset, next) != next
    }
}

pub(crate) type Viewport = Rc<Cell<Option<Size>>>;

/// The 1-based terminal cell under a window position, clamped to the panel.
pub(crate) fn cell_at(
    position: gpui::Point<gpui::Pixels>,
    bounds: Option<gpui::Bounds<gpui::Pixels>>,
    size: Option<Size>,
) -> Option<(u16, u16)> {
    let (bounds, size) = (bounds?, size?);
    let cell = |offset: gpui::Pixels, extent: gpui::Pixels, count: u16| {
        let last = f32::from(count.saturating_sub(1));
        (f32::from(offset) / f32::from(extent).max(1.) * f32::from(count)).clamp(0., last) as u16
            + 1
    };
    Some((
        cell(position.x - bounds.left(), bounds.size.width, size.cols()),
        cell(position.y - bounds.top(), bounds.size.height, size.rows()),
    ))
}

pub(crate) fn measure(viewport: Viewport) -> impl IntoElement {
    canvas(
        move |bounds, _, cx| {
            let text = cx.text_system();
            let font_id = text.resolve_font(&font(terminal_font()));
            if let Ok(cell) = text.advance(font_id, px(FONT_SIZE), 'M') {
                let cols = (f32::from(bounds.size.width) / f32::from(cell.width)) as u16;
                let rows = (f32::from(bounds.size.height) / LINE_HEIGHT) as u16;
                viewport.set((cols > 0 && rows > 0).then(|| Size::for_viewport(cols, rows)));
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full()
    .top_0()
    .left_0()
}

fn color(color: Color, default: u32) -> u32 {
    let rgb = |r: u8, g: u8, b: u8| u32::from_be_bytes([0, r, g, b]);
    match color {
        Color::Default => default,
        Color::Rgb(r, g, b) => rgb(r, g, b),
        Color::Idx(n @ 0..=15) => theme().ansi[n as usize],
        Color::Idx(n @ 16..=231) => {
            let n = n - 16;
            let level = |n| if n == 0 { 0 } else { 55 + 40 * n };
            rgb(level(n / 36), level(n / 6 % 6), level(n % 6))
        }
        Color::Idx(n) => {
            let gray = 8 + (n - 232) * 10;
            rgb(gray, gray, gray)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Context, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Render, Window};

    fn row(text: &str) -> Vec<StyledCell> {
        text.graphemes(true)
            .map(|text| StyledCell {
                text: text.into(),
                ..Default::default()
            })
            .collect()
    }

    #[test]
    fn pointer_positions_map_to_one_based_cells_inside_the_panel() {
        let bounds = Some(gpui::Bounds::new(
            gpui::point(px(100.), px(50.)),
            gpui::size(px(800.), px(240.)),
        ));
        let size = Some(Size::for_viewport(80, 24));
        let at = |x: f32, y: f32| cell_at(gpui::point(px(x), px(y)), bounds, size);
        assert_eq!(at(100., 50.), Some((1, 1)));
        assert_eq!(at(505., 175.), Some((41, 13)));
        assert_eq!(at(5000., 5000.), Some((80, 24)));
        assert_eq!(at(0., 0.), Some((1, 1)));
        assert_eq!(cell_at(gpui::point(px(1.), px(1.)), None, size), None);
        assert_eq!(cell_at(gpui::point(px(1.), px(1.)), bounds, None), None);
    }

    #[test]
    fn faint_text_still_reads_on_the_light_terminal() {
        crate::theme::set_preference(crate::theme::Preference::Light);
        let mut run = remuda_core::protocol::collapse_runs(&row("x")).remove(0);
        run.dim = true;
        let (faint, bg) = run_colors(&run);
        assert!(crate::theme::contrast(faint, bg) >= 4.5);
    }

    #[test]
    fn faint_text_is_drawn_between_its_color_and_the_background() {
        use crate::theme::{contrast, preference, set_preference, Preference, DARK};

        let mut run = remuda_core::protocol::collapse_runs(&row("x")).remove(0);
        let previous = preference();
        set_preference(Preference::Dark);
        let normal = run_colors(&run);
        run.dim = true;
        let (faint, bg) = run_colors(&run);
        set_preference(previous);

        assert_eq!(normal, (DARK.fg, DARK.bg));
        assert_eq!(bg, DARK.bg);
        assert!((4.5..contrast(normal.0, bg)).contains(&contrast(faint, bg)));
        run.fg = Color::Rgb(255, 0, 0);
        run.bg = Color::Rgb(0, 0, 0);
        assert_eq!(run_colors(&run), (0x990000, 0x000000));
        run.inverse = true;
        assert_eq!(run_colors(&run), (0x660000, 0xff0000));
    }

    #[test]
    fn reflow_preserves_wide_glyphs_soft_wraps_and_terminal_links() {
        let mut cells = row("ab한");
        cells[2].wide = true;
        cells[2].hyperlink = Some("remuda:///docs/guide.md".into());
        let mut frame = Screen::from_cells(vec![cells, row("cd"), row("end")]).unwrap();
        frame.wrapped = vec![true, false, false];
        let frame = frame.reflow(3);
        let text: Vec<String> = frame
            .rows
            .iter()
            .map(|row| row.iter().map(|run| run.text.as_str()).collect())
            .collect();
        assert_eq!(text, ["ab", "한c", "d", "end"]);
        assert_eq!(frame.wrapped, [true, true, false, false]);
        assert_eq!(
            frame.rows[1][0].hyperlink.as_deref(),
            Some("remuda:///docs/guide.md")
        );
    }

    #[test]
    fn selection_joins_soft_wraps_and_preserves_hard_breaks() {
        let mut frame = Screen::from_cells(vec![row("x한"), row("글 "), row("emoji 🌿.")]).unwrap();
        frame.wrapped = vec![true, false, false];
        let state = TextSelection::default();
        state.start(
            frame,
            TextPoint { row: 2, byte: 10 },
            gpui::point(px(0.), px(0.)),
        );
        assert!(state.finish(TextPoint { row: 0, byte: 1 }, gpui::point(px(5.), px(0.))));
        assert_eq!(
            state.0.borrow().as_ref().unwrap().text().as_deref(),
            Some("한글\nemoji 🌿")
        );
    }

    struct TerminalFixture {
        selection: TextSelection,
        screen: Screen,
        focus: gpui::FocusHandle,
        clicks: Rc<Cell<u32>>,
    }

    impl Render for TerminalFixture {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let clicks = self.clicks.clone();
            let open: LinkHandler = Rc::new(move |_, _, _| clicks.set(clicks.get() + 1));
            div()
                .track_focus(&self.focus)
                .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                    if this
                        .selection
                        .copy(&event.keystroke, Some(&this.screen), cx)
                    {
                        cx.stop_propagation();
                    }
                }))
                .child(self.screen.view(&self.selection, Some(open)))
        }
    }

    #[gpui::test]
    fn dragging_across_link_copies_text_without_opening_it(cx: &mut gpui::TestAppContext) {
        let clicks = Rc::new(Cell::new(0));
        let fixture_clicks = clicks.clone();
        let (_, cx) = cx.add_window_view(move |window, cx| {
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            let screen = Screen::from_cells(vec![vec![StyledCell {
                text: "한글 🌿 terminal".into(),
                hyperlink: Some("https://example.org/remuda/guide".into()),
                ..Default::default()
            }]])
            .unwrap();
            TerminalFixture {
                selection: TextSelection::default(),
                screen,
                focus,
                clicks: fixture_clicks,
            }
        });
        let link = cx.debug_bounds("terminal-link-0-0").unwrap();
        let from = gpui::point(link.left() + px(1.), link.center().y);
        let to = gpui::point(link.right() - px(1.), link.center().y);
        cx.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: from,
            ..Default::default()
        });
        cx.simulate_event(MouseMoveEvent {
            position: to,
            pressed_button: Some(MouseButton::Left),
            ..Default::default()
        });
        cx.simulate_event(MouseUpEvent {
            button: MouseButton::Left,
            position: to,
            ..Default::default()
        });
        cx.simulate_keystrokes("ctrl-shift-c");
        assert_eq!(
            cx.read(|app| app.read_from_clipboard().unwrap().text().unwrap()),
            "한글 🌿 terminal"
        );
        assert_eq!(clicks.get(), 0);
        cx.simulate_click(link.center(), gpui::Modifiers::none());
        assert_eq!(clicks.get(), 1);
    }
}
