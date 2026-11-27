use gpui::{
    App, AppContext, BorderStyle, Bounds, Context, CursorStyle, Div, Font, FontWeight,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, ShapedLine,
    Stateful, TextRun, Window, WindowBounds, WindowOptions, canvas, deferred, div, fill, outline,
    point, prelude::*, px, rgb, rgba, size,
};
use vpci_core::{Event, LogEntry, Status, Vm};

use crate::controller::{GUTTER, LINE_HEIGHT, LogView, Manager, PADDING, line_bytes};

pub(super) fn open_window(cx: &mut App) {
    let bounds = Bounds::centered(None, size(px(880.), px(520.)), cx);
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(630.), px(380.))),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some("VirtualPCI Device Manager".into()),
                ..Default::default()
            }),
            ..Default::default()
        },
        |window, cx| {
            let view = cx.new(Manager::new);
            view.read(cx).focus.focus(window);
            let weak = view.downgrade();
            window.on_window_should_close(cx, move |_, cx| {
                weak.update(cx, Manager::close_window).unwrap_or(true)
            });
            view
        },
    )
    .expect("Open VirtualPCI window");
    cx.activate(true);
}

const CANVAS: u32 = 0x1c1c1c;
const CHROME: u32 = 0x202020;
const FIELD: u32 = 0x282828;
const HOVER: u32 = 0x333333;
const RULE: u32 = 0x393939;
const TEXT: u32 = 0xffffff;
const SECONDARY: u32 = 0xffffffc4;
const DIM: u32 = 0x727b88;
const ACCENT: u32 = 0x8caecb;
const SELECTED: u32 = 0x343434;
const CONNECTED: u32 = 0x9abe9e;
const WARNING: u32 = 0xd5b269;
const ERROR: u32 = 0xe39b97;

const RAIL_WIDTH: f32 = 240.;
const STRIP_HEIGHT: f32 = 38.;
const STATUS_HEIGHT: f32 = 26.;
const ROW_HEIGHT: f32 = 28.;
const PAD: f32 = 12.;

fn row() -> Div {
    div().flex().items_center()
}

fn column() -> Div {
    div().flex().flex_col()
}

fn flex_label() -> Div {
    div().flex_1().min_w_0().truncate()
}

fn bar() -> Div {
    row().flex_shrink_0().px(px(PAD)).gap_2().bg(rgb(CHROME))
}

fn strip() -> Div {
    bar()
        .h(px(STRIP_HEIGHT))
        .border_b_1()
        .border_color(rgb(RULE))
}

fn frame<E: Styled>(element: E, background: u32, border: u32) -> E {
    element
        .bg(rgb(background))
        .border_1()
        .border_color(rgb(border))
        .rounded(px(3.))
}

fn button(id: &'static str, enabled: bool) -> Stateful<Div> {
    row()
        .id(id)
        .justify_center()
        .rounded(px(3.))
        .when(enabled, |button| {
            button.cursor_pointer().hover(|style| style.bg(rgb(HOVER)))
        })
}

fn option_row() -> Div {
    row().gap_2().h(px(ROW_HEIGHT)).px_2()
}

fn heading(label: &'static str) -> Div {
    div().font_weight(FontWeight::SEMIBOLD).child(label)
}

fn control(
    id: &'static str,
    label: &'static str,
    enabled: bool,
    click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    frame(
        button(id, enabled),
        if enabled { FIELD } else { CHROME },
        RULE,
    )
    .h(px(24.))
    .px_2()
    .text_color(rgb(if enabled { TEXT } else { DIM }))
    .when(enabled, |button| button.on_click(click))
    .child(label)
}

#[derive(Clone, Copy)]
enum LogAction {
    Clear,
    Copy,
}

impl LogAction {
    fn label(self) -> &'static str {
        match self {
            Self::Clear => "Clear log",
            Self::Copy => "Copy selection or all logs",
        }
    }
}

struct Tooltip(&'static str);

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        frame(div(), FIELD, RULE)
            .px_2()
            .py_1()
            .text_color(rgb(TEXT))
            .text_size(px(11.))
            .child(self.0)
    }
}

fn drawing(
    paint: impl FnOnce(Bounds<Pixels>, &mut Window, &mut App) + 'static,
) -> gpui::Canvas<()> {
    canvas(
        |_, _, _| {},
        |bounds, (), window, cx| paint(bounds, window, cx),
    )
}

fn log_action(id: &'static str, action: LogAction, enabled: bool) -> Stateful<Div> {
    let color = if enabled { rgba(SECONDARY) } else { rgb(DIM) };
    let icon = drawing(move |bounds, window, _| {
        let rect =
            |x, y, w, h| Bounds::new(bounds.origin + point(px(x), px(y)), size(px(w), px(h)));
        match action {
            LogAction::Clear => {
                window.paint_quad(outline(rect(4., 5., 8., 9.), color, BorderStyle::Solid));
                window.paint_quad(fill(rect(3., 4., 10., 1.), color));
                window.paint_quad(fill(rect(6., 2., 4., 1.), color));
            }
            LogAction::Copy => {
                window.paint_quad(outline(rect(2., 2., 8., 9.), color, BorderStyle::Solid));
                window.paint_quad(fill(rect(5., 5., 8., 9.), rgb(CHROME)));
                window.paint_quad(outline(rect(5., 5., 8., 9.), color, BorderStyle::Solid));
            }
        }
    })
    .size(px(16.));
    button(id, enabled)
        .size(px(22.))
        .tooltip(move |_, cx| cx.new(|_| Tooltip(action.label())).into())
        .child(icon)
}
fn small_label() -> Div {
    div().text_size(px(11.)).text_color(rgba(SECONDARY))
}

fn vm_state(vm: &Vm) -> Div {
    small_label().flex_shrink_0().child(vm.state_label())
}

impl Manager {
    fn vm_picker(&self, cx: &mut Context<Self>) -> Div {
        let enabled = self.picker_enabled();
        let vm = self.selected_vm();
        let label = vm.map(|vm| vm.name.as_str()).unwrap_or_else(|| {
            if self.loading {
                "Loading virtual machines…"
            } else if self.vms.is_empty() {
                "No virtual machines"
            } else {
                "Select a virtual machine"
            }
        });
        let border = if self.vm_picker.is_some() {
            ACCENT
        } else {
            RULE
        };
        let trigger = frame(option_row().id("vm-picker"), FIELD, border)
            .when(enabled, |button| {
                button
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(HOVER)))
                    .on_click(cx.listener(|view, _, window, cx| view.toggle_picker(window, cx)))
            })
            .child(flex_label().child(label.to_owned()))
            .when_some(vm, |button, vm| button.child(vm_state(vm)))
            .child(div().text_color(rgba(SECONDARY)).child("▾"));

        let Some(active) = self.vm_picker else {
            return div().child(trigger);
        };

        let menu = frame(div().id("vm-options"), FIELD, RULE)
            .max_h(px(ROW_HEIGHT * 7. + 2.))
            .overflow_y_scroll()
            .track_scroll(&self.vm_scroll)
            .children(self.vms.iter().enumerate().map(|(index, vm)| {
                option_row()
                    .id(("vm-option", index))
                    .cursor_pointer()
                    .bg(rgb(if active == index { SELECTED } else { FIELD }))
                    .hover(|style| style.bg(rgb(HOVER)))
                    .on_click(cx.listener(move |view, _, _, cx| view.choose_vm(index, cx)))
                    .child(flex_label().child(vm.name.clone()))
                    .child(vm_state(vm))
            }));

        div().relative().h(px(ROW_HEIGHT)).child(
            deferred(
                div()
                    .id("vm-dropdown")
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .occlude()
                    .on_mouse_down_out(cx.listener(|view, _, _, cx| view.close_picker(cx)))
                    .child(trigger)
                    .child(menu),
            )
            .with_priority(1),
        )
    }

    fn vm_toolbar(&self, cx: &mut Context<Self>) -> Div {
        let enabled = self.can_refresh();
        let refresh = button("refresh", enabled)
            .size(px(28.))
            .text_size(px(21.))
            .text_color(if enabled {
                rgba(SECONDARY)
            } else {
                rgba((DIM << 8) | 0xff)
            })
            .tooltip(|_, cx| {
                cx.new(|_| Tooltip("Refresh virtual machines and profiles"))
                    .into()
            })
            .when(enabled, |button| {
                button.on_click(cx.listener(|view, _, _, cx| view.refresh(cx)))
            })
            .child("↻");
        column()
            .border_b_1()
            .border_color(rgb(RULE))
            .child(
                bar()
                    .h(px(42.))
                    .child(div().w(px(RAIL_WIDTH)).child(self.vm_picker(cx)))
                    .child(refresh),
            )
            .when_some(self.list_error.clone(), |pane, error| {
                pane.child(div().px(px(PAD)).pb_2().text_color(rgb(ERROR)).child(error))
            })
    }

    fn profiles_pane(&self, cx: &mut Context<Self>) -> Div {
        let enabled = self.profiles_enabled();
        column()
            .w(px(RAIL_WIDTH))
            .flex_shrink_0()
            .min_h_0()
            .bg(rgb(CANVAS))
            .border_r_1()
            .border_color(rgb(RULE))
            .child(strip().child(heading("Device profiles")))
            .child(
                column()
                    .id("profiles")
                    .flex_1()
                    .p(px(PAD))
                    .gap_1()
                    .overflow_y_scroll()
                    .when_some(self.profiles_error.clone(), |pane, error| {
                        pane.child(small_label().text_color(rgb(ERROR)).child(error))
                    })
                    .children(self.profiles.iter().enumerate().map(|(index, entry)| {
                        let id = entry.id.clone();
                        let selected = entry.id == self.selected_profile;
                        let label = entry
                            .profile
                            .as_ref()
                            .map_or(entry.id.as_str(), |profile| profile.name.as_str());
                        column()
                            .id(("device-profile", index))
                            .px_2()
                            .py_1()
                            .rounded(px(3.))
                            .border_1()
                            .border_color(rgb(if selected { ACCENT } else { CANVAS }))
                            .bg(rgb(if selected { SELECTED } else { CANVAS }))
                            .when(enabled, |item| {
                                item.cursor_pointer()
                                    .hover(|style| style.bg(rgb(HOVER)))
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.select_profile(id.clone(), cx)
                                    }))
                            })
                            .child(div().truncate().child(label.to_owned()))
                            .child(
                                small_label()
                                    .truncate()
                                    .child(format!("{}/device.toml", entry.id)),
                            )
                            .when(selected, |item| {
                                item.when_some(
                                    entry.profile.as_ref().err().cloned(),
                                    |item, error| {
                                        item.child(
                                            small_label().text_color(rgb(ERROR)).child(error),
                                        )
                                    },
                                )
                            })
                    })),
            )
    }

    fn workspace_pane(&self, cx: &mut Context<Self>) -> Div {
        let attach = control(
            "attach",
            "Attach",
            self.can_attach(),
            cx.listener(|view, _, window, cx| view.attach(window, cx)),
        );
        let detach = control(
            "detach",
            "Detach",
            self.can_detach(),
            cx.listener(|view, _, _, cx| view.detach(cx)),
        );
        let toolbar = strip()
            .child(heading("Log").flex_1())
            .child(attach)
            .child(detach);
        let error = match &self.status {
            Status::Failed(error) => Some(
                div()
                    .px(px(PAD))
                    .py_2()
                    .border_b_1()
                    .border_color(rgb(RULE))
                    .text_color(rgb(ERROR))
                    .child(error.clone()),
            ),
            _ => None,
        };
        column()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(toolbar)
            .children(error)
            .child(self.log.render_panel(cx))
    }

    fn status_bar(&self, cx: &mut Context<Self>) -> Div {
        let (status, color) = match self.status {
            Status::Detached => ("Detached", DIM),
            Status::Attaching => ("Attaching…", WARNING),
            Status::Attached => ("Attached", CONNECTED),
            Status::Detaching => ("Detaching…", WARNING),
            Status::Failed(_) => ("Connection failed", ERROR),
        };
        let status_bar = bar()
            .h(px(STATUS_HEIGHT))
            .border_t_1()
            .border_color(rgb(RULE))
            .text_size(px(11.))
            .text_color(rgba(SECONDARY))
            .child(div().size(px(7.)).rounded_full().bg(rgb(color)))
            .child(div().text_color(rgb(TEXT)).child(status))
            .child(flex_label().children(self.selected_vm().map(|vm| vm.name.clone())));
        let count = self.log.len();
        let unit = if count == 1 { "event" } else { "events" };
        let clear = log_action("clear-log", LogAction::Clear, count > 0)
            .on_click(cx.listener(|view, _, _, cx| view.clear_log(cx)));
        let copy = log_action("copy-log", LogAction::Copy, count > 0)
            .on_click(cx.listener(|view, _, _, cx| view.log.copy(true, cx)));
        status_bar
            .child(format!("{count} {unit}"))
            .child(clear)
            .child(copy)
    }
}

impl Render for Manager {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("workspace")
            .track_focus(&self.focus)
            .on_mouse_move(cx.listener(|view, event: &MouseMoveEvent, _, cx| {
                view.log.drag(event.position, event.dragging(), cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|view, event: &MouseUpEvent, _, cx| {
                    view.log.drag(event.position, false, cx);
                }),
            )
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                view.handle_key_down(event, window, cx);
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(CHROME))
            .text_color(rgb(TEXT))
            .font_family(self.ui_font)
            .text_size(px(13.))
            .child(self.vm_toolbar(cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(self.profiles_pane(cx))
                    .child(self.workspace_pane(cx)),
            )
            .child(self.status_bar(cx))
    }
}

pub(super) fn shape_log_entry(entry: &LogEntry, font: &Font, window: &Window) -> ShapedLine {
    let (tag, color) = match &entry.event {
        Event::Diagnostic(_) => ("INFO", rgb(ACCENT)),
        Event::Access(_) => ("PCI", rgba(SECONDARY)),
        Event::GuestMessage(_) => ("RX", rgb(CONNECTED)),
        Event::DroppedAccess(_) => ("WARN", rgb(WARNING)),
    };
    let timestamp = format!("{:>8.3}s  ", entry.elapsed.as_secs_f64());
    let label = format!("{tag:<5} ");
    let message = entry.event.to_string().replace(['\r', '\n'], " ");
    let run = |len, color: gpui::Rgba| TextRun {
        len,
        font: font.clone(),
        color: color.into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window.text_system().shape_line(
        format!("{timestamp}{label}{message}").into(),
        px(12.),
        &[
            run(timestamp.len(), rgba(SECONDARY)),
            run(label.len(), color),
            run(message.len(), rgb(TEXT)),
        ],
        None,
    )
}

impl LogView {
    fn render_panel(&self, cx: &mut Context<Manager>) -> Div {
        let height = px(self.len().max(1) as f32 * LINE_HEIGHT + PADDING * 2.);
        let view = cx.weak_entity();
        let surface = drawing(move |bounds, window, cx| {
            let Some(view) = view.upgrade() else { return };
            let log = &view.read(cx).log;
            let clip = window.content_mask().bounds;
            let top = bounds.top() + px(PADDING);
            let first = (f32::from(clip.top() - top) / LINE_HEIGHT) as usize;
            let last = (f32::from(clip.bottom() - top) / LINE_HEIGHT).ceil() as usize;
            let selection = log.selection();
            let end = last.min(log.len());
            for index in first..end {
                let Some(line) = view.read(cx).log.rows.get(index).cloned() else {
                    break;
                };
                let origin = point(
                    bounds.left() + px(GUTTER),
                    top + px(index as f32 * LINE_HEIGHT),
                );
                if !selection.is_empty()
                    && (selection.start.row..=selection.end.row).contains(&index)
                {
                    let bytes = line_bytes(&selection, index, line.len());
                    let start = line.x_for_index(bytes.start);
                    let newline = if index < selection.end.row {
                        px(5.)
                    } else {
                        px(0.)
                    };
                    let width = line.x_for_index(bytes.end) + newline - start;
                    let highlight =
                        Bounds::new(origin + point(start, px(0.)), size(width, px(LINE_HEIGHT)));
                    window.paint_quad(fill(highlight, rgb(0x354d66)));
                }
                let _ = line.paint(origin, px(LINE_HEIGHT), window, cx);
            }
        })
        .w(self.width + px(GUTTER * 2.))
        .h(height)
        .flex_shrink_0();

        let view = cx.weak_entity();
        let thumb = drawing(move |bounds, window, cx| {
            if let Some((left, width)) = view.upgrade().and_then(|view| view.read(cx).log.thumb()) {
                let origin = bounds.origin + point(left, px(2.));
                let thumb = Bounds::new(origin, size(width, bounds.size.height - px(3.)));
                window.paint_quad(fill(thumb, rgb(0x606060)));
            }
        })
        .size_full();

        let start_selection = cx.listener(|view, event: &MouseDownEvent, window, cx| {
            view.log.start_selection(event, window, cx);
        });
        let start_scroll = cx.listener(|view, event: &MouseDownEvent, _, cx| {
            view.log.start_scroll(event, cx);
        });

        let placeholder = self.is_empty().then(|| {
            div()
                .absolute()
                .top(px(PADDING))
                .left(px(GUTTER))
                .text_color(rgba(SECONDARY))
                .child("No events")
        });
        let viewport = div()
            .id("log-scroll")
            .track_focus(&self.focus)
            .track_scroll(&self.scroll)
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_scroll()
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(MouseButton::Left, start_selection)
            .child(surface)
            .children(placeholder);
        let scrollbar = div()
            .id("log-hscroll")
            .h(px(9.))
            .flex_shrink_0()
            .bg(rgb(CHROME))
            .border_t_1()
            .border_color(rgb(RULE))
            .on_mouse_down(MouseButton::Left, start_scroll)
            .child(thumb);

        column()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .bg(rgb(CANVAS))
            .child(viewport)
            .child(scrollbar)
    }
}
