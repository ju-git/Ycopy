//! Main dialog (native Win32 controls through `native-windows-gui`).

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use native_windows_gui as nwg;
use nwg::{Event, EventData, MousePressEvent};

use crate::copier::{self, Job, Progress, Summary};
use crate::format;
use crate::graph::RateHistory;
use crate::i18n::{Lang, Translator};

/// `WS_EX_ACCEPTFILES`: lets a control receive files dropped from Explorer.
const WS_EX_ACCEPTFILES: u32 = 0x0000_0010;
/// Resource id of the icon embedded by `build.rs`.
const ICON_RESOURCE_ID: usize = 1;
const PROGRESS_STEPS: u32 = 1000;

/// Messages sent by the copy thread to the UI thread.
enum Update {
    Progress(Progress),
    Done(usize),
    Failed(String),
    Finished(Result<Summary, String>),
}

struct Shared {
    queue: Mutex<Vec<Update>>,
    cancel: AtomicBool,
}

struct Running {
    shared: Arc<Shared>,
    files: Vec<PathBuf>,
    thread: Option<JoinHandle<()>>,
}

/// What the status bar shows. Kept as data (not text) so it can be
/// re-rendered when the interface language changes.
#[derive(Clone, Copy, Default)]
enum StatusView {
    #[default]
    Ready,
    Starting,
    Progress(Progress),
    Done { copied: usize, elapsed: Duration, rate: f64 },
    Partial { copied: usize, failed: usize },
    Cancelled,
}

/// Width/height of the language selector, and room reserved for it in the status bar.
const LANG_COMBO_WIDTH: i32 = 150;
const STATUS_BAR_HEIGHT: u32 = 26;

/// The file list has two columns: the path, then a clickable delete mark.
const PATH_COLUMN_WIDTH: i32 = 480;
const DELETE_COLUMN: usize = 1;
const DELETE_COLUMN_WIDTH: i32 = 34;
const DELETE_MARK: &str = "\u{2715}";

/// Width added to the window when the options panel (on the right) is open.
const PANEL_WIDTH: i32 = 240;
/// Left edge and width of the controls of the options panel.
const PANEL_X: i32 = 586;
const PANEL_CONTROL_WIDTH: i32 = 200;
/// Index of each unit in the unit selector, and its factor in bytes.
const UNIT_FACTORS: [u64; 3] = [1024, 1024 * 1024, 1024 * 1024 * 1024];
const DEFAULT_UNIT: usize = 2;
const DEFAULT_LIMIT: &str = "30";

/// The throughput graph sits under the progress bar; the window grows by
/// `GRAPH_EXTRA_HEIGHT` the first time it is needed.
const GRAPH_Y: i32 = 400;
const GRAPH_HEIGHT: i32 = 90;
const GRAPH_EXTRA_HEIGHT: i32 = 100;

#[derive(Default)]
struct App {
    window: nwg::Window,
    icon: nwg::Icon,
    title_font: nwg::Font,
    icon_frame: nwg::ImageFrame,
    title: nwg::Label,
    drop_label: nwg::Label,
    list: nwg::ListView,
    dest1_label: nwg::Label,
    dest1: nwg::TextInput,
    dest1_btn: nwg::Button,
    dest2_label: nwg::Label,
    dest2: nwg::TextInput,
    dest2_btn: nwg::Button,
    progress: nwg::ProgressBar,
    go: nwg::Button,
    graph: nwg::ExternCanvas,
    options_btn: nwg::Button,
    limit_check: nwg::CheckBox,
    limit_value: nwg::TextInput,
    limit_unit: nwg::ComboBox<String>,
    status: nwg::StatusBar,
    lang_combo: nwg::ComboBox<String>,
    notice: nwg::Notice,
    files_dialog: nwg::FileDialog,
    folder_dialog: nwg::FileDialog,

    /// Current translator; changed at run time by the language selector
    /// (the choice is deliberately never persisted).
    tr: RefCell<Option<Translator>>,
    status_view: RefCell<StatusView>,
    /// Files not processed yet; mirrors the content of `list`.
    pending: RefCell<Vec<PathBuf>>,
    running: RefCell<Option<Running>>,
    failures: RefCell<Vec<String>>,
    history: RefCell<RateHistory>,
    panel_open: Cell<bool>,
    graph_shown: Cell<bool>,
    /// A cancellation was confirmed and the copy thread is stopping.
    cancelling: Cell<bool>,
}

/// Opens the main window and runs the message loop until it is closed.
pub fn run(tr: Translator, dest1: Option<PathBuf>, dest2: Option<PathBuf>) {
    nwg::init().expect("failed to initialise the Windows GUI");
    let mut font = nwg::Font::default();
    if nwg::Font::builder().family("Segoe UI").size(16).build(&mut font).is_ok() {
        nwg::Font::set_global_default(Some(font));
    }

    let app = Rc::new(App::build(tr, dest1, dest2));

    let handler_app = Rc::clone(&app);
    let handler = nwg::full_bind_event_handler(&app.window.handle, move |evt, data, handle| {
        handler_app.on_event(evt, data, handle);
    });

    nwg::dispatch_thread_events();
    nwg::unbind_event_handler(&handler);
}

/// Text of the options button; the arrow shows where the panel is (or goes).
fn options_text(tr: &Translator, open: bool) -> String {
    format!("{} {}", tr.t("options"), if open { "\u{00AB}" } else { "\u{00BB}" })
}

/// Names of the rate units, in the order of [`UNIT_FACTORS`].
fn unit_names(tr: &Translator) -> Vec<String> {
    ["unit.kb", "unit.rate", "unit.gb"].iter().map(|k| tr.t(k).to_owned()).collect()
}

impl App {
    fn t(&self, key: &str) -> String {
        self.t_f(key, &[])
    }

    fn build(tr: Translator, dest1: Option<PathBuf>, dest2: Option<PathBuf>) -> App {
        let mut app = App::default();

        let embed = nwg::EmbedResource::load(None).ok();
        let _ = nwg::Icon::builder()
            .source_embed(embed.as_ref())
            .source_embed_id(ICON_RESOURCE_ID)
            .size(Some((48, 48)))
            .build(&mut app.icon);
        let _ = nwg::Font::builder().family("Segoe UI").size(34).weight(700).build(&mut app.title_font);

        nwg::Window::builder()
            .flags(nwg::WindowFlags::WINDOW | nwg::WindowFlags::VISIBLE)
            .size((574, 430))
            .center(true)
            .title(tr.t("app.title"))
            .icon(Some(&app.icon))
            .build(&mut app.window)
            .expect("window");
        let w = &app.window;

        nwg::ImageFrame::builder()
            .parent(w)
            .position((16, 10))
            .size((48, 48))
            .icon(Some(&app.icon))
            .build(&mut app.icon_frame)
            .expect("icon frame");
        nwg::Label::builder()
            .parent(w)
            .text(tr.t("app.title"))
            .font(Some(&app.title_font))
            .position((74, 14))
            .size((300, 44))
            .build(&mut app.title)
            .expect("title");

        nwg::Label::builder()
            .parent(w)
            .text(tr.t("drop.enabled"))
            .position((16, 68))
            .size((542, 20))
            .build(&mut app.drop_label)
            .expect("drop label");
        nwg::ListView::builder()
            .parent(w)
            .list_style(nwg::ListViewStyle::Detailed)
            .flags(nwg::ListViewFlags::VISIBLE | nwg::ListViewFlags::SINGLE_SELECTION)
            .ex_flags(nwg::ListViewExFlags::FULL_ROW_SELECT)
            .ex_window_flags(WS_EX_ACCEPTFILES)
            .position((16, 90))
            .size((542, 150))
            .build(&mut app.list)
            .expect("drop zone");
        app.list.insert_column(nwg::InsertListViewColumn {
            index: Some(0),
            fmt: Some(nwg::ListViewColumnFlags::LEFT),
            width: Some(PATH_COLUMN_WIDTH),
            text: None,
        });
        app.list.insert_column(nwg::InsertListViewColumn {
            index: Some(1),
            fmt: Some(nwg::ListViewColumnFlags::CENTER),
            width: Some(DELETE_COLUMN_WIDTH),
            text: None,
        });

        let rows = [
            ("dest1.label", dest1.as_ref(), 250, 0),
            ("dest2.label", dest2.as_ref(), 304, 1),
        ];
        for (key, initial, y, which) in rows {
            let (label, input, button) = if which == 0 {
                (&mut app.dest1_label, &mut app.dest1, &mut app.dest1_btn)
            } else {
                (&mut app.dest2_label, &mut app.dest2, &mut app.dest2_btn)
            };
            nwg::Label::builder().parent(w).text(tr.t(key)).position((16, y)).size((542, 20)).build(label).expect("label");
            nwg::TextInput::builder()
                .parent(w)
                .text(&initial.map(|p| p.display().to_string()).unwrap_or_default())
                .position((16, y + 20))
                .size((492, 25))
                .build(input)
                .expect("input");
            nwg::Button::builder()
                .parent(w)
                .text(tr.t("browse"))
                .position((516, y + 19))
                .size((42, 27))
                .build(button)
                .expect("browse button");
        }

        nwg::ProgressBar::builder()
            .parent(w)
            .range(0..PROGRESS_STEPS)
            .position((16, 368))
            .size((420, 22))
            .build(&mut app.progress)
            .expect("progress");
        nwg::Button::builder()
            .parent(w)
            .text(tr.t("go"))
            .position((446, 363))
            .size((112, 32))
            .build(&mut app.go)
            .expect("go button");
        nwg::ExternCanvas::builder()
            .parent(Some(w))
            .position((16, GRAPH_Y))
            .size((542, GRAPH_HEIGHT))
            .build(&mut app.graph)
            .expect("graph");
        app.graph.set_visible(false);

        nwg::Button::builder()
            .parent(w)
            .text(&options_text(&tr, false))
            .position((446, 16))
            .size((112, 30))
            .build(&mut app.options_btn)
            .expect("options button");

        // Options panel (right of the main area, revealed by the options button).
        nwg::CheckBox::builder()
            .parent(w)
            .text(tr.t("options.limit"))
            .position((PANEL_X, 90))
            .size((PANEL_CONTROL_WIDTH, 24))
            .build(&mut app.limit_check)
            .expect("limit checkbox");
        nwg::TextInput::builder()
            .parent(w)
            .text(DEFAULT_LIMIT)
            .position((PANEL_X + 18, 122))
            .size((90, 25))
            .build(&mut app.limit_value)
            .expect("limit value");
        nwg::ComboBox::<String>::builder()
            .parent(w)
            .collection(unit_names(&tr))
            .selected_index(Some(DEFAULT_UNIT))
            .position((PANEL_X + 116, 122))
            .size((84, 200))
            .build(&mut app.limit_unit)
            .expect("limit unit");
        app.limit_check.set_visible(false);
        app.limit_value.set_visible(false);
        app.limit_unit.set_visible(false);

        nwg::StatusBar::builder().parent(w).text(tr.t("status.ready")).build(&mut app.status).expect("status bar");
        app.status.set_min_height(STATUS_BAR_HEIGHT);
        nwg::Notice::builder().parent(w).build(&mut app.notice).expect("notice");

        // Language selector, laid over the right end of the status bar
        // (created after it so that it is drawn on top).
        let (client_w, client_h) = w
            .handle
            .hwnd()
            .and_then(|h| crate::platform::client_size(h.cast()))
            .unwrap_or((574, 431));
        let current = Lang::ALL.iter().position(|&l| l == tr.lang());
        nwg::ComboBox::<String>::builder()
            .parent(w)
            .collection(Lang::ALL.iter().map(|l| l.native_name().to_owned()).collect())
            .selected_index(current)
            .position((client_w - LANG_COMBO_WIDTH - 4, client_h - STATUS_BAR_HEIGHT as i32 + 1))
            .size((LANG_COMBO_WIDTH, 200))
            .build(&mut app.lang_combo)
            .expect("language selector");
        if let Some(h) = app.lang_combo.handle.hwnd() {
            crate::platform::raise_child(h.cast());
        }

        nwg::FileDialog::builder()
            .title(tr.t("dialog.files"))
            .action(nwg::FileDialogAction::Open)
            .multiselect(true)
            .build(&mut app.files_dialog)
            .expect("file dialog");
        nwg::FileDialog::builder()
            .title(tr.t("dialog.folder"))
            .action(nwg::FileDialogAction::OpenDirectory)
            .build(&mut app.folder_dialog)
            .expect("folder dialog");

        app.tr = RefCell::new(Some(tr));
        app.refresh_controls();
        app
    }

    /// Re-applies every translatable text with the current translator.
    fn apply_language(&self) {
        self.window.set_text(&self.t("app.title"));
        self.dest1_label.set_text(&self.t("dest1.label"));
        self.dest2_label.set_text(&self.t("dest2.label"));
        self.go.set_text(&self.go_text());
        self.drop_label.set_text(&self.t("drop.enabled"));
        self.limit_check.set_text(&self.t("options.limit"));
        if let Some(tr) = self.tr.borrow().as_ref() {
            self.options_btn.set_text(&options_text(tr, self.panel_open.get()));
            let selected = self.limit_unit.selection();
            self.limit_unit.set_collection(unit_names(tr));
            self.limit_unit.set_selection(selected);
        }
        self.redraw_graph();
        self.files_dialog.set_title(&self.t("dialog.files"));
        self.folder_dialog.set_title(&self.t("dialog.folder"));
        self.render_status();
    }

    fn on_language_selected(&self) {
        let Some(lang) = self.lang_combo.selection().and_then(|i| Lang::ALL.get(i).copied()) else {
            return;
        };
        if self.tr.borrow().as_ref().is_some_and(|t| t.lang() == lang) {
            return;
        }
        *self.tr.borrow_mut() = Some(Translator::new(lang));
        self.apply_language();
    }

    fn set_status(&self, view: StatusView) {
        *self.status_view.borrow_mut() = view;
        self.render_status();
    }

    fn render_status(&self) {
        let text = match *self.status_view.borrow() {
            StatusView::Ready => self.t("status.ready"),
            StatusView::Starting => "...".to_owned(),
            StatusView::Progress(p) => {
                let eta = p.eta().map(format::duration).unwrap_or_else(|| "--".into());
                self.t_f("status.progress", &[&format::duration(p.elapsed), &eta, &self.rate_text(p.rate())])
            }
            StatusView::Done { copied, elapsed, rate } => self.t_f(
                "status.done",
                &[&copied.to_string(), &format::duration(elapsed), &self.rate_text(rate)],
            ),
            StatusView::Partial { copied, failed } => {
                self.t_f("status.partial", &[&copied.to_string(), &failed.to_string()])
            }
            StatusView::Cancelled => self.t("status.cancelled"),
        };
        self.status.set_text(0, &text);
    }

    fn on_event(&self, evt: Event, data: EventData, handle: nwg::ControlHandle) {
        match evt {
            Event::OnWindowClose if handle == self.window.handle => self.on_close(),
            Event::OnButtonClick if handle == self.go.handle => self.on_go_clicked(),
            Event::OnButtonClick if handle == self.options_btn.handle => self.toggle_options(),
            Event::OnButtonClick if handle == self.limit_check.handle => self.update_panel(),
            Event::OnPaint if handle == self.graph.handle => self.paint_graph(),
            Event::OnTextInput if handle == self.limit_value.handle => self.on_limit_text(),
            Event::OnButtonClick if handle == self.dest1_btn.handle => self.browse_folder(&self.dest1),
            Event::OnButtonClick if handle == self.dest2_btn.handle => self.browse_folder(&self.dest2),
            Event::OnTextInput => self.refresh_controls(),
            Event::OnComboxBoxSelection if handle == self.lang_combo.handle => self.on_language_selected(),
            Event::OnNotice => self.on_notice(),
            // A click on a row is reported by the control itself (it swallows the
            // mouse-up); a click on the empty area only shows up as a mouse-up.
            Event::OnListViewClick if handle == self.list.handle => {
                let (row, column) = data.on_list_view_item_index();
                self.on_row_click(row, column);
            }
            Event::OnMousePress(MousePressEvent::MousePressLeftUp) if handle == self.list.handle => {
                let on_row = self.list.handle.hwnd().and_then(|h| crate::platform::list_view_hit_test(h.cast()));
                if on_row.is_none() && self.list.enabled() {
                    self.browse_files();
                }
            }
            Event::OnFileDrop if handle == self.list.handle => {
                let dropped = data.on_file_drop().files().into_iter().map(PathBuf::from);
                self.add_files(dropped);
            }
            _ => {}
        }
    }

    // ---- state -----------------------------------------------------------

    fn destinations_ready(&self) -> bool {
        let (a, b) = (self.dest1.text(), self.dest2.text());
        let (a, b) = (a.trim(), b.trim());
        !a.is_empty() && !b.is_empty() && !crate::same_folder(a.as_ref(), b.as_ref())
    }

    /// Enables/disables controls according to the current state.
    fn refresh_controls(&self) {
        let running = self.running.borrow().is_some();
        let ready = self.destinations_ready();

        // Everything is usable from the start; only "Go" waits for both destinations.
        self.list.set_enabled(!running);
        // "Go!" while idle; "Cancel" while copying (unusable once a cancellation is under way).
        self.go.set_text(&self.go_text());
        self.go.set_enabled(if running { !self.cancelling.get() } else { ready });
        for edit in [&self.dest1, &self.dest2] {
            edit.set_enabled(!running);
        }
        for button in [&self.dest1_btn, &self.dest2_btn] {
            button.set_enabled(!running);
        }
        // The limit is read once, when the copy starts.
        self.limit_check.set_enabled(!running);
        self.limit_value.set_enabled(!running);
        self.limit_unit.set_enabled(!running);
    }

    // ---- options panel and graph -----------------------------------------

    /// Resizes the window by `(dw, dh)` pixels and re-places what is anchored to its edges.
    fn resize_window_by(&self, dw: i32, dh: i32) {
        let (w, h) = self.window.size();
        self.window.set_size((w as i32 + dw).max(1) as u32, (h as i32 + dh).max(1) as u32);
        if let Some((client_w, client_h)) = self.window.handle.hwnd().and_then(|h| crate::platform::client_size(h.cast())) {
            self.lang_combo
                .set_position(client_w - LANG_COMBO_WIDTH - 4, client_h - STATUS_BAR_HEIGHT as i32 + 1);
        }
        if let Some(h) = self.status.handle.hwnd() {
            crate::platform::refit_status_bar(h.cast());
        }
    }

    /// Opens or closes the options panel on the right of the window.
    fn toggle_options(&self) {
        let open = !self.panel_open.get();
        self.panel_open.set(open);
        self.resize_window_by(if open { PANEL_WIDTH } else { -PANEL_WIDTH }, 0);
        if let Some(tr) = self.tr.borrow().as_ref() {
            self.options_btn.set_text(&options_text(tr, open));
        }
        self.update_panel();
    }

    fn limit_enabled(&self) -> bool {
        self.limit_check.check_state() == nwg::CheckBoxState::Checked
    }

    /// Shows the controls of the panel; the value and unit only when the limit is on.
    fn update_panel(&self) {
        let open = self.panel_open.get();
        let limited = open && self.limit_enabled();
        self.limit_check.set_visible(open);
        self.limit_value.set_visible(limited);
        self.limit_unit.set_visible(limited);
    }

    /// Keeps only digits in the limit field.
    fn on_limit_text(&self) {
        let text = self.limit_value.text();
        let digits: String = text.chars().filter(char::is_ascii_digit).take(6).collect();
        if digits != text {
            self.limit_value.set_text(&digits);
        }
    }

    /// The rate limit chosen in the panel, in bytes per second (`None` = unlimited).
    fn rate_limit(&self) -> Option<u64> {
        if !self.limit_enabled() {
            return None;
        }
        let value: u64 = self.limit_value.text().trim().parse().ok()?;
        let factor = UNIT_FACTORS[self.limit_unit.selection().unwrap_or(DEFAULT_UNIT).min(UNIT_FACTORS.len() - 1)];
        (value > 0).then(|| value.saturating_mul(factor))
    }

    fn redraw_graph(&self) {
        if let Some(h) = self.graph.handle.hwnd() {
            crate::platform::invalidate(h.cast());
        }
    }

    fn paint_graph(&self) {
        let Some(hwnd) = self.graph.handle.hwnd() else { return };
        let history = self.history.borrow();
        let label = self.t_f("graph.speed", &[&self.rate_text(history.current())]);
        crate::platform::paint_rate_graph(hwnd.cast(), history.samples(), history.scale_max(), &label);
    }

    /// Reveals the graph under the progress bar (the window grows the first time).
    fn show_graph(&self) {
        if !self.graph_shown.replace(true) {
            self.resize_window_by(0, GRAPH_EXTRA_HEIGHT);
            self.graph.set_visible(true);
        }
        self.history.borrow_mut().clear();
        self.redraw_graph();
    }

    fn add_files(&self, paths: impl IntoIterator<Item = PathBuf>) {
        if !self.list.enabled() {
            return;
        }
        {
            let mut pending = self.pending.borrow_mut();
            for path in paths {
                if path.is_file() && !pending.contains(&path) {
                    self.push_row(pending.len(), &path);
                    pending.push(path);
                }
            }
        }
        self.refresh_controls();
    }

    /// Appends a row (path + delete mark) at index `row` of the list view.
    fn push_row(&self, row: usize, path: &std::path::Path) {
        for (column, text) in [(0, path.display().to_string()), (DELETE_COLUMN, DELETE_MARK.to_owned())] {
            self.list.insert_item(nwg::InsertListViewItem {
                index: Some(row as i32),
                column_index: column as i32,
                text: Some(text),
            });
        }
    }

    /// Click on a row of the file list: the delete mark removes it, the path
    /// opens the file picker (like the empty area does).
    fn on_row_click(&self, row: usize, column: usize) {
        if !self.list.enabled() || row >= self.pending.borrow().len() {
            return;
        }
        if column == DELETE_COLUMN {
            self.pending.borrow_mut().remove(row);
            self.list.remove_item(row);
            self.refresh_controls();
        } else {
            self.browse_files();
        }
    }

    fn browse_files(&self) {
        if self.files_dialog.run(Some(&self.window)) {
            if let Ok(items) = self.files_dialog.get_selected_items() {
                self.add_files(items.into_iter().map(PathBuf::from));
            }
        }
    }

    fn browse_folder(&self, target: &nwg::TextInput) {
        if self.folder_dialog.run(Some(&self.window)) {
            if let Ok(folder) = self.folder_dialog.get_selected_item() {
                target.set_text(&folder.to_string_lossy());
                self.refresh_controls();
            }
        }
    }

    // ---- copy ------------------------------------------------------------

    fn go_text(&self) -> String {
        self.t(if self.running.borrow().is_some() { "cancel" } else { "go" })
    }

    fn on_go_clicked(&self) {
        if self.running.borrow().is_some() {
            self.confirm_cancel();
        } else {
            self.start();
        }
    }

    /// Asks for confirmation, then stops the copy (partial files are removed by the engine).
    fn confirm_cancel(&self) {
        // No `RefCell` borrow may be held here: the dialog runs a nested message
        // loop, during which the copy can finish and update the state.
        let choice = nwg::modal_message(
            &self.window,
            &nwg::MessageParams {
                title: &self.t("app.title"),
                content: &self.t("cancel.confirm"),
                buttons: nwg::MessageButtons::YesNo,
                icons: nwg::MessageIcons::Question,
            },
        );
        if !matches!(choice, nwg::MessageChoice::Yes) {
            return;
        }
        if let Some(running) = self.running.borrow().as_ref() {
            running.shared.cancel.store(true, Ordering::Relaxed);
            self.cancelling.set(true);
        }
        self.refresh_controls();
    }

    fn start(&self) {
        if self.running.borrow().is_some() || !self.destinations_ready() || self.pending.borrow().is_empty() {
            return;
        }
        let job = Job {
            files: self.pending.borrow().clone(),
            dest1: PathBuf::from(self.dest1.text().trim()),
            dest2: PathBuf::from(self.dest2.text().trim()),
            rate_limit: self.rate_limit(),
        };
        self.failures.borrow_mut().clear();
        self.cancelling.set(false);
        self.progress.set_pos(0);
        self.show_graph();

        let shared = Arc::new(Shared { queue: Mutex::new(Vec::new()), cancel: AtomicBool::new(false) });
        let worker_shared = Arc::clone(&shared);
        let sender = self.notice.sender();
        let tr = self.tr.borrow().clone().expect("translator");
        let files = job.files.clone();

        let thread = std::thread::spawn(move || {
            let push = |update: Update| {
                let mut queue = worker_shared.queue.lock().unwrap();
                // Only the latest progress snapshot matters.
                if let (Update::Progress(_), Some(Update::Progress(_))) = (&update, queue.last()) {
                    queue.pop();
                }
                queue.push(update);
                drop(queue);
                sender.notice();
            };
            let result = copier::run(&job, &worker_shared.cancel, &mut |event| match event {
                copier::Event::Progress(p) => push(Update::Progress(p)),
                copier::Event::FileDone { index } => push(Update::Done(index)),
                copier::Event::FileFailed { error, .. } => push(Update::Failed(tr.copy_error(error))),
            });
            push(Update::Finished(result.map_err(|e| tr.f("error.dest_folder", &[&e.to_string()]))));
        });

        *self.running.borrow_mut() = Some(Running { shared, files, thread: Some(thread) });
        self.set_status(StatusView::Starting);
        self.refresh_controls();
    }

    fn on_notice(&self) {
        let updates = {
            let running = self.running.borrow();
            let Some(running) = running.as_ref() else { return };
            std::mem::take(&mut *running.shared.queue.lock().unwrap())
        };

        let mut last_progress = None;
        let mut finished = None;
        for update in updates {
            match update {
                Update::Progress(p) => last_progress = Some(p),
                Update::Done(index) => self.remove_pending(index),
                Update::Failed(message) => self.failures.borrow_mut().push(message),
                Update::Finished(result) => finished = Some(result),
            }
        }

        if let Some(p) = last_progress {
            self.progress.set_pos((p.fraction() * PROGRESS_STEPS as f64) as u32);
            self.set_status(StatusView::Progress(p));
            if self.history.borrow_mut().record(p.elapsed, p.bytes_done) {
                self.redraw_graph();
            }
        }
        if let Some(result) = finished {
            self.finish(result);
        }
    }

    fn remove_pending(&self, job_index: usize) {
        let running = self.running.borrow();
        let Some(path) = running.as_ref().and_then(|r| r.files.get(job_index)) else { return };
        let mut pending = self.pending.borrow_mut();
        if let Some(pos) = pending.iter().position(|p| p == path) {
            pending.remove(pos);
            self.list.remove_item(pos);
        }
    }

    fn finish(&self, result: Result<Summary, String>) {
        if let Some(mut running) = self.running.borrow_mut().take() {
            if let Some(thread) = running.thread.take() {
                let _ = thread.join();
            }
        }
        let failures = std::mem::take(&mut *self.failures.borrow_mut());
        self.cancelling.set(false);

        match result {
            Ok(summary) => {
                self.progress.set_pos(if summary.failed.is_empty() && !summary.cancelled { PROGRESS_STEPS } else { 0 });
                self.set_status(if summary.cancelled {
                    StatusView::Cancelled
                } else if summary.failed.is_empty() {
                    StatusView::Done { copied: summary.copied, elapsed: summary.elapsed, rate: summary.rate() }
                } else {
                    StatusView::Partial { copied: summary.copied, failed: summary.failed.len() }
                });
                if !failures.is_empty() {
                    self.show_error(&self.t_f("error.details", &[&failures.len().to_string(), &failures.join("\n")]));
                }
            }
            Err(message) => {
                self.set_status(StatusView::Ready);
                self.show_error(&message);
            }
        }
        self.refresh_controls();
    }

    fn show_error(&self, message: &str) {
        nwg::modal_error_message(&self.window, &self.t("error.title"), message);
    }

    fn on_close(&self) {
        // Ask the copy thread to stop (it removes any partial file) and wait for it.
        if let Some(mut running) = self.running.borrow_mut().take() {
            running.shared.cancel.store(true, Ordering::Relaxed);
            if let Some(thread) = running.thread.take() {
                let _ = thread.join();
            }
        }
        nwg::stop_thread_dispatch();
    }

    // ---- text helpers ----------------------------------------------------

    fn t_f(&self, key: &str, args: &[&str]) -> String {
        self.tr.borrow().as_ref().expect("translator").f(key, args)
    }

    fn rate_text(&self, bytes_per_sec: f64) -> String {
        let tr = self.tr.borrow();
        let tr = tr.as_ref().expect("translator");
        tr.rate(bytes_per_sec)
    }
}
