use std::{collections::VecDeque, ops::Range, time::Duration};

use gpui::{
    App, AppContext, ClipboardItem, Context, FocusHandle, KeyDownEvent, MouseDownEvent, Pixels,
    Point, ScrollHandle, ShapedLine, Window, font, point, px,
};
use vpci_core::{LogEntry, ProfileDirectory, ProfileEntry, Session, Status, Vm, list_vms};

use crate::ui::shape_log_entry;

pub(super) struct Manager {
    pub(super) focus: FocusHandle,
    pub(super) vm_scroll: ScrollHandle,
    pub(super) vm_picker: Option<usize>,
    pub(super) ui_font: &'static str,
    pub(super) log_font: &'static str,
    pub(super) vms: Vec<Vm>,
    selected: Option<String>,
    pub(super) loading: bool,
    pub(super) list_error: Option<String>,
    pub(super) profiles: Vec<ProfileEntry>,
    pub(super) selected_profile: String,
    pub(super) profiles_error: Option<String>,
    session: Option<Session>,
    pub(super) status: Status,
    closing: bool,
    pub(super) log: LogView,
}

impl Manager {
    pub(super) fn new(cx: &mut Context<Self>) -> Self {
        let fonts = cx.text_system().all_font_names();
        let prefer = |family, fallback| {
            if fonts.iter().any(|name| name == family) {
                family
            } else {
                fallback
            }
        };
        let mut view = Self {
            focus: cx.focus_handle(),
            vm_scroll: ScrollHandle::new(),
            vm_picker: None,
            ui_font: prefer("Inter", ".SystemUIFont"),
            log_font: prefer("IBM Plex Mono", "Consolas"),
            vms: Vec::new(),
            selected: None,
            loading: false,
            list_error: None,
            profiles: Vec::new(),
            selected_profile: "template".into(),
            profiles_error: None,
            session: None,
            status: Status::Detached,
            closing: false,
            log: LogView::new(cx, CAPACITY),
        };
        view.refresh(cx);
        view
    }

    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.session.is_some() {
            return;
        }
        self.loading = true;
        self.vm_picker = None;
        self.list_error = None;
        let work = cx.background_spawn(async {
            (
                list_vms(),
                ProfileDirectory::beside_executable().and_then(|dir| dir.list()),
            )
        });
        cx.spawn(async move |view, cx| {
            let (vms, profiles) = work.await;
            let _ = view.update(cx, |view, cx| {
                view.loading = false;
                match profiles {
                    Ok(profiles) => {
                        view.profiles = profiles;
                        view.profiles_error = if view.profiles.is_empty() {
                            Some("No device.toml profiles found beside the executable.".into())
                        } else {
                            if !view
                                .profiles
                                .iter()
                                .any(|entry| entry.id == view.selected_profile)
                            {
                                view.selected_profile = view.profiles[0].id.clone();
                            }
                            None
                        };
                    }
                    Err(error) => {
                        view.profiles.clear();
                        view.profiles_error = Some(error);
                    }
                }
                match vms {
                    Ok(vms) => {
                        if view
                            .selected
                            .as_ref()
                            .is_some_and(|id| !vms.iter().any(|vm| &vm.id == id))
                        {
                            view.selected = None;
                        }
                        view.vms = vms;
                    }
                    Err(error) => view.list_error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn selected_vm(&self) -> Option<&Vm> {
        self.selected
            .as_ref()
            .and_then(|id| self.vms.iter().find(|vm| &vm.id == id))
    }

    pub(super) fn picker_enabled(&self) -> bool {
        self.session.is_none() && !self.loading && !self.vms.is_empty()
    }

    fn open_picker(&mut self, cx: &mut Context<Self>) {
        if !self.picker_enabled() {
            return;
        }
        let index = self
            .vms
            .iter()
            .position(|vm| Some(&vm.id) == self.selected.as_ref())
            .unwrap_or(0);
        self.highlight_vm(index, cx);
    }

    fn move_picker(&mut self, down: bool, cx: &mut Context<Self>) {
        let Some(index) = self.vm_picker else {
            self.open_picker(cx);
            return;
        };
        let index = if down {
            (index + 1).min(self.vms.len() - 1)
        } else {
            index.saturating_sub(1)
        };
        self.highlight_vm(index, cx);
    }

    fn highlight_vm(&mut self, index: usize, cx: &mut Context<Self>) {
        self.vm_picker = Some(index);
        self.vm_scroll.scroll_to_item(index);
        cx.notify();
    }

    pub(super) fn close_picker(&mut self, cx: &mut Context<Self>) {
        if self.vm_picker.take().is_some() {
            cx.notify();
        }
    }

    pub(super) fn choose_vm(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.picker_enabled()
            && let Some(vm) = self.vms.get(index)
        {
            self.selected = Some(vm.id.clone());
            self.close_picker(cx);
        }
    }

    pub(super) fn attach(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading || self.session.is_some() {
            return;
        }
        let Some(vm) = self.selected_vm().filter(|vm| vm.is_running()).cloned() else {
            return;
        };
        let session = ProfileDirectory::beside_executable()
            .and_then(|directory| directory.load(&self.selected_profile))
            .and_then(|profile| Session::attach(vm, profile, None, true));
        self.close_picker(cx);
        self.focus.focus(window);
        match session {
            Ok(session) => self.session = Some(session),
            Err(error) => {
                self.status = Status::Failed(error);
                cx.notify();
                return;
            }
        }
        self.log.clear();
        self.status = Status::Attaching;
        cx.notify();
        cx.spawn_in(window, async move |view, cx| {
            loop {
                let interval = cx
                    .update(|window, cx| {
                        view.update(cx, |view, cx| {
                            if !view.poll_session(window, cx) {
                                return None;
                            }
                            Some(Duration::from_millis(50))
                        })
                        .ok()
                        .flatten()
                    })
                    .ok()
                    .flatten();
                let Some(interval) = interval else {
                    break;
                };
                cx.background_executor().timer(interval).await;
            }
        })
        .detach();
    }

    fn poll_session(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(session) = &self.session else {
            return false;
        };
        let status = session.status();
        let changed = status != self.status;
        self.status = status;
        let limit = if self.status.is_finished() {
            usize::MAX
        } else {
            512
        };
        let log_changed = self.log.push(
            (0..limit).map_while(|_| session.next_event()),
            self.log_font,
            window,
        );
        if changed || log_changed {
            cx.notify();
        }
        if self.status.is_finished() {
            self.session = None;
            if self.closing {
                window.remove_window();
                cx.quit();
            } else {
                self.refresh(cx);
            }
            return false;
        }
        true
    }

    pub(super) fn detach(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = &self.session {
            session.request_detach();
            self.status = session.status();
            cx.notify();
        }
    }

    pub(super) fn close_window(&mut self, cx: &mut Context<Self>) -> bool {
        if self.session.is_some() {
            self.closing = true;
            self.detach(cx);
            return false;
        }
        cx.quit();
        true
    }

    pub(super) fn can_refresh(&self) -> bool {
        self.session.is_none() && !self.loading
    }

    pub(super) fn can_detach(&self) -> bool {
        self.session.is_some() && self.status != Status::Detaching
    }

    pub(super) fn can_attach(&self) -> bool {
        self.session.is_none()
            && !self.loading
            && self.selected_vm().is_some_and(Vm::is_running)
            && self.profiles.iter().any(|entry| {
                entry.id == self.selected_profile
                    && entry
                        .profile
                        .as_ref()
                        .is_ok_and(|profile| profile.backend.is_none())
            })
    }

    pub(super) fn select_profile(&mut self, id: String, cx: &mut Context<Self>) {
        if self.session.is_none() {
            self.selected_profile = id;
            self.close_picker(cx);
            cx.notify();
        }
    }

    pub(super) fn profiles_enabled(&self) -> bool {
        self.session.is_none() && !self.loading
    }

    pub(super) fn toggle_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window);
        if self.vm_picker.is_some() {
            self.close_picker(cx);
        } else {
            self.open_picker(cx);
        }
    }

    pub(super) fn clear_log(&mut self, cx: &mut Context<Self>) {
        if !self.log.is_empty() {
            self.log.clear();
            cx.notify();
        }
    }

    pub(super) fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.log.handle_shortcut(event, window, cx) {
            cx.stop_propagation();
            return;
        }
        if event.keystroke.modifiers.modified() {
            return;
        }
        match (event.keystroke.key.as_str(), self.vm_picker) {
            ("f5", _) => self.refresh(cx),
            ("up", _) => self.move_picker(false, cx),
            ("down", _) => self.move_picker(true, cx),
            ("escape", _) => self.close_picker(cx),
            ("enter", Some(index)) => self.choose_vm(index, cx),
            ("enter", None) if self.can_attach() => self.attach(window, cx),
            ("enter" | "space", _) => self.open_picker(cx),
            _ => return,
        }
        cx.stop_propagation();
    }
}

const CAPACITY: usize = 1000;
pub(super) const LINE_HEIGHT: f32 = 18.;
pub(super) const PADDING: f32 = 8.;
pub(super) const GUTTER: f32 = 12.;

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Position {
    pub(super) row: usize,
    byte: usize,
}

pub(super) struct LogView {
    pub(super) rows: VecDeque<ShapedLine>,
    pub(super) scroll: ScrollHandle,
    pub(super) focus: FocusHandle,
    capacity: usize,
    pub(super) width: Pixels,
    anchor: Position,
    end: Position,
    selecting: bool,
    thumb_grab: Option<Pixels>,
}

impl LogView {
    fn new(cx: &App, capacity: usize) -> Self {
        Self {
            rows: VecDeque::new(),
            scroll: ScrollHandle::new(),
            focus: cx.focus_handle(),
            capacity,
            width: px(0.),
            anchor: Position::default(),
            end: Position::default(),
            selecting: false,
            thumb_grab: None,
        }
    }

    pub(super) fn len(&self) -> usize {
        self.rows.len()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    fn clear(&mut self) {
        self.rows.clear();
        self.width = px(0.);
        self.anchor = Position::default();
        self.end = self.anchor;
        self.selecting = false;
        self.thumb_grab = None;
        self.scroll.set_offset(point(px(0.), px(0.)));
    }

    fn push(
        &mut self,
        entries: impl Iterator<Item = LogEntry>,
        family: &'static str,
        window: &Window,
    ) -> bool {
        let offset = self.scroll.offset();
        let follow = !self.selecting && offset.y + self.scroll.max_offset().height <= px(1.);
        let previous = self.len();
        let font = font(family);
        for entry in entries {
            let line = shape_log_entry(&entry, &font, window);
            self.width = self.width.max(line.width);
            self.rows.push_back(line);
        }
        if self.len() == previous {
            return false;
        }
        let dropped = self.len().saturating_sub(self.capacity);
        if self
            .rows
            .drain(..dropped)
            .any(|line| line.width == self.width)
        {
            self.width = self
                .rows
                .iter()
                .map(|line| line.width)
                .fold(px(0.), Pixels::max);
        }
        for position in [&mut self.anchor, &mut self.end] {
            if position.row < dropped {
                *position = Position::default();
            } else {
                position.row -= dropped;
            }
        }
        if follow {
            self.scroll.scroll_to_bottom();
        } else if dropped != 0 {
            self.scroll.set_offset(point(
                offset.x,
                (offset.y + px(dropped as f32 * LINE_HEIGHT)).min(px(0.)),
            ));
        }
        true
    }

    pub(super) fn selection(&self) -> Range<Position> {
        self.anchor.min(self.end)..self.anchor.max(self.end)
    }

    fn position_at(&self, mouse: Point<Pixels>) -> Position {
        let local = mouse - self.scroll.bounds().origin - self.scroll.offset();
        let y = f32::from(local.y - px(PADDING));
        let row = ((y / LINE_HEIGHT) as usize).min(self.len() - 1);
        let line = &self.rows[row];
        let byte = if y < 0. {
            0
        } else if y >= LINE_HEIGHT * self.len() as f32 {
            line.len()
        } else {
            let x = local.x - px(GUTTER);
            if x >= line.width {
                line.len()
            } else {
                line.closest_index_for_x(x.max(px(0.)))
            }
        };
        Position { row, byte }
    }

    fn last_position(&self) -> Position {
        Position {
            row: self.len().saturating_sub(1),
            byte: self.rows.back().map_or(0, ShapedLine::len),
        }
    }

    pub(super) fn copy(&self, all_if_empty: bool, cx: &mut App) {
        let mut range = self.selection();
        if range.is_empty() && all_if_empty {
            range = Position::default()..self.last_position();
        }
        if range.is_empty() {
            return;
        }
        let lines: Vec<_> = self
            .rows
            .iter()
            .enumerate()
            .take(range.end.row + 1)
            .skip(range.start.row)
            .map(|(row, line)| &line.text[line_bytes(&range, row, line.len())])
            .collect();
        cx.write_to_clipboard(ClipboardItem::new_string(lines.join("\n")));
    }

    fn handle_shortcut(
        &mut self,
        event: &KeyDownEvent,
        window: &Window,
        cx: &mut Context<Manager>,
    ) -> bool {
        let key = &event.keystroke;
        if !self.focus.is_focused(window)
            || !key.modifiers.control
            || key.modifiers.alt
            || key.modifiers.platform
        {
            return false;
        }
        match key.key.as_str() {
            "a" => {
                self.anchor = Position::default();
                self.end = self.last_position();
                cx.notify();
            }
            "c" => self.copy(false, cx),
            _ => return false,
        }
        true
    }

    pub(super) fn drag(&mut self, mouse: Point<Pixels>, pressed: bool, cx: &mut Context<Manager>) {
        if !pressed {
            self.selecting = false;
            self.thumb_grab = None;
            return;
        }
        if let Some(grab) = self.thumb_grab {
            self.scroll_horizontal(mouse.x, grab, cx);
        } else if self.selecting && !self.is_empty() {
            let viewport = self.scroll.bounds();
            let delta = point(
                mouse.x.clamp(viewport.left(), viewport.right()) - mouse.x,
                mouse.y.clamp(viewport.top(), viewport.bottom()) - mouse.y,
            );
            let max = self.scroll.max_offset();
            let offset = self.scroll.offset() + delta;
            self.scroll.set_offset(point(
                offset.x.clamp(-max.width, px(0.)),
                offset.y.clamp(-max.height, px(0.)),
            ));
            self.end = self.position_at(mouse);
            cx.notify();
        }
    }

    pub(super) fn thumb(&self) -> Option<(Pixels, Pixels)> {
        let width = self.scroll.bounds().size.width;
        let overflow = self.scroll.max_offset().width;
        if width <= px(0.) || overflow <= px(0.) {
            return None;
        }
        let thumb = (width * (f32::from(width) / f32::from(width + overflow)))
            .max(px(24.))
            .min(width);
        let left = (width - thumb) * (f32::from(-self.scroll.offset().x) / f32::from(overflow));
        Some((left, thumb))
    }

    fn scroll_horizontal(&self, mouse_x: Pixels, grab: Pixels, cx: &mut Context<Manager>) {
        if let Some((_, thumb)) = self.thumb() {
            let viewport = self.scroll.bounds();
            let travel = f32::from(viewport.size.width - thumb);
            if travel > 0. {
                let ratio = (f32::from(mouse_x - viewport.left() - grab) / travel).clamp(0., 1.);
                self.scroll.set_offset(point(
                    -self.scroll.max_offset().width * ratio,
                    self.scroll.offset().y,
                ));
                cx.notify();
            }
        }
    }

    pub(super) fn start_selection(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Manager>,
    ) {
        self.focus.focus(window);
        if !self.is_empty() {
            self.end = self.position_at(event.position);
            if !event.modifiers.shift {
                self.anchor = self.end;
            }
            self.selecting = true;
            cx.notify();
        }
    }

    pub(super) fn start_scroll(&mut self, event: &MouseDownEvent, cx: &mut Context<Manager>) {
        if let Some((left, width)) = self.thumb() {
            let x = event.position.x - self.scroll.bounds().left() - left;
            let grab = if (px(0.)..=width).contains(&x) {
                x
            } else {
                width / 2.
            };
            self.thumb_grab = Some(grab);
            self.scroll_horizontal(event.position.x, grab, cx);
        }
    }
}

pub(super) fn line_bytes(selection: &Range<Position>, row: usize, length: usize) -> Range<usize> {
    let start = if row == selection.start.row {
        selection.start.byte
    } else {
        0
    };
    let end = if row == selection.end.row {
        selection.end.byte
    } else {
        length
    };
    start..end
}
