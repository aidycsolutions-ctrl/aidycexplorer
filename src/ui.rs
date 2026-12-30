//! Ventana del explorador.

use std::cell::{Cell, RefCell};
use std::cmp::Reverse;
use std::collections::{HashMap, VecDeque};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use gtk::gdk::{DragAction, ModifierType};
use gtk::gdk_pixbuf::Pixbuf;
use gtk::gio::{self, prelude::*};
use gtk::glib::{self, clone, Propagation};
use gtk::prelude::*;
use gtk::{gdk, pango};

use crate::archives;
use crate::disks;
use crate::fs::{self, count, human_size, DirEntry, Location};
use crate::player;
use crate::settings::{self, Section};
use crate::sizes::FolderSizer;
use crate::wallpaper;

const MUTED: &str = "#9DB0B9"; // ax_muted de style.css

// Columnas del ListStore; la fila N es `entries[N]`.
const COL_ICON: u32 = 0;
const COL_NAME: u32 = 1;
const COL_SIZE: u32 = 2;
const COL_MTIME: u32 = 3;
const COL_KIND: u32 = 4;
const COL_PIXBUF: u32 = 5;

const LIST_ICON: i32 = 24;
const ICON_VIEW_SIZE: i32 = 64;
const THUMB_SIZE: i32 = 80;
/// Separación mínima entre columnas de iconos.
const ICON_GAP: i32 = 6;
/// Se usa la primera instalada, si `$TERMINAL` no dice otra; todas abren en la carpeta
/// desde la que se lanzan.
const TERMINALS: [&str; 9] = [
    "xdg-terminal-exec",
    "kitty",
    "alacritty",
    "foot",
    "ghostty",
    "konsole",
    "gnome-terminal",
    "xfce4-terminal",
    "xterm",
];
const PREVIEW_MAX: i32 = 232;
const PREVIEW_ICON: i32 = 96;
const NARROW: i32 = 900;

const NO_ACTION: DragAction = DragAction::empty();

type Action = fn(&Rc<Explorer>);

thread_local! {
    /// Para los avisos del hilo de tamaños, que no puede llevar widgets.
    static EXPLORER: RefCell<Weak<Explorer>> = const { RefCell::new(Weak::new()) };
}

#[derive(Clone, Copy, PartialEq)]
enum ViewMode {
    List,
    Icons,
}

#[derive(Clone, Copy, PartialEq)]
enum Sort {
    Name,
    Size,
    Kind,
    Mtime,
}

/// Cómo se escribe cada orden en las preferencias.
const SORT_NAMES: [(Sort, &str); 4] = [
    (Sort::Name, "name"),
    (Sort::Size, "size"),
    (Sort::Kind, "kind"),
    (Sort::Mtime, "mtime"),
];

/// Pasado este tiempo, otra letra empieza un filtro nuevo.
const TYPING_PAUSE: Duration = Duration::from_secs(1);

const DEVICES: &str = "Dispositivos";

/// Lo que hay detrás de cada fila de la barra lateral.
struct Place {
    /// `None` en un disco sin montar y en el aviso de una sección vacía.
    target: Option<Location>,
    pinned: bool,
    disk: Option<Disk>,
}

/// Lo que se puede hacer con un disco. `System` son los que GVfs no lleva.
#[derive(Clone)]
enum Disk {
    Eject(gio::Mount),
    EjectSystem(PathBuf),
    Mount(gio::Volume),
    MountSystem(PathBuf),
}

/// La extracción en marcha.
struct Extraction {
    archive: PathBuf,
    dest: PathBuf,
    cancel: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

#[derive(Default)]
struct History {
    visited: Vec<Location>,
    index: usize,
}

struct Explorer {
    window: gtk::Window,
    store: gtk::ListStore,
    list_view: gtk::TreeView,
    icon_view: gtk::IconView,
    columns: Vec<(Sort, gtk::TreeViewColumn)>,
    view_stack: gtk::Stack,
    places: gtk::ListBox,

    logo: gtk::Image,
    back_button: gtk::Button,
    forward_button: gtk::Button,
    up_button: gtk::Button,
    home_group: gtk::Box,
    search: gtk::SearchEntry,
    list_mode_button: gtk::ToggleButton,
    icons_mode_button: gtk::ToggleButton,
    hidden_button: gtk::ToggleButton,
    new_folder_label: gtk::Label,
    details_button: gtk::ToggleButton,

    pathbar: gtk::Stack,
    crumbs: gtk::Box,
    path_entry: gtk::Entry,

    empty_icon: gtk::Image,
    empty_title: gtk::Label,
    empty_hint: gtk::Label,

    preview_box: gtk::Box,
    preview_image: gtk::Image,
    preview_kind: gtk::Label,
    preview_title: gtk::Label,
    preview_meta: gtk::Label,
    /// Tamaño, contenido, modificado y ubicación.
    preview_rows: [(gtk::Label, gtk::Label); 4],
    preview_actions: gtk::Box,
    preview_open: gtk::Button,
    preview_open_with: gtk::Button,
    sizes_button: gtk::Button,

    status: gtk::Label,
    free_label: gtk::Label,
    free_bar: gtk::LevelBar,

    sizer: FolderSizer,
    location: RefCell<Location>,
    entries: RefCell<Vec<DirEntry>>,
    /// GTK 3 no guarda los gestos: sin esto dejaría de funcionar.
    places_click: gtk::GestureMultiPress,
    place_rows: RefCell<Vec<Place>>,
    /// Deja de avisar si nadie lo guarda.
    volumes: gio::VolumeMonitor,
    extraction: RefCell<Option<Extraction>>,
    /// Comprimido, destino y contraseña de las que esperan.
    extract_queue: RefCell<VecDeque<(PathBuf, PathBuf, Option<String>)>>,
    extract_box: gtk::Box,
    extract_spinner: gtk::Spinner,
    extract_label: gtk::Label,
    history: RefCell<History>,
    view_mode: Cell<ViewMode>,
    sort: Cell<Sort>,
    sort_desc: Cell<bool>,
    /// Archivos copiados o cortados; verdadero si se cortaron.
    clipboard: RefCell<(Vec<PathBuf>, bool)>,
    pending_select: RefCell<Option<PathBuf>>,
    /// Letras pulsadas sobre la lista: solo se ve lo que empieza por ellas.
    prefix: RefCell<String>,
    prefix_time: Cell<Instant>,
    prefix_button: gtk::Button,
    press_path: RefCell<Option<gtk::TreePath>>,
    drop_dest: RefCell<Option<Location>>,
    /// La selección o los botones cambian por código, no por el usuario.
    syncing: Cell<bool>,
    details_wanted: Cell<bool>,
    details_forced: Cell<bool>,
    layout_width: Cell<i32>,
    icons: RefCell<HashMap<(String, i32), Option<Pixbuf>>>,
}

pub fn run(argument: Option<&OsStr>) {
    install_style();
    if let Some(icon) = logo_pixbuf(256) {
        gtk::Window::set_default_icon(&icon);
    }
    let explorer = Explorer::new();
    let last = explorer.restore_settings();
    let (location, select) = fs::resolve_start(argument.or(last.as_deref().map(OsStr::new)));
    explorer.navigate(location, select);
    explorer.window.show_all();
    explorer
        .preview_box
        .set_visible(explorer.details_wanted.get());
    explorer.window.connect_destroy(clone!(
        #[weak]
        explorer,
        move |_| {
            explorer.sizer.close();
            explorer.stop_extractions();
            // Cerrar el explorador no corta la música: se sale al cerrar el reproductor.
            match player::window() {
                Some(player) => {
                    player.connect_destroy(|_| gtk::main_quit());
                }
                None => gtk::main_quit(),
            }
        }
    ));
    gtk::main();
}

fn install_style() {
    prefer_aidycos_icons();
    let css = gtk::CssProvider::new();
    css.load_from_data(include_bytes!("style.css"))
        .expect("style.css no es válido");
    if let Some(screen) = gdk::Screen::default() {
        gtk::StyleContext::add_provider_for_screen(
            &screen,
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_USER,
        );
    }
}

/// Usa los iconos de AidyCOS si la sesión sigue con un tema antiguo; un tema moderno
/// elegido por el usuario se respeta.
fn prefer_aidycos_icons() {
    let Some(settings) = gtk::Settings::default() else {
        return;
    };
    let current = settings
        .property::<Option<String>>("gtk-icon-theme-name")
        .unwrap_or_default()
        .to_lowercase();
    if !["", "tango", "hicolor", "gnome", "locolor"].contains(&current.as_str()) {
        return;
    }
    for base in [
        glib::home_dir().join(".local/share/icons"),
        "/usr/share/icons".into(),
    ] {
        if base.join("AidyCOS/index.theme").is_file() {
            settings.set_property("gtk-icon-theme-name", "AidyCOS");
            return;
        }
    }
}

// --- Piezas sueltas ---------------------------------------------------------

fn logo_pixbuf(size: i32) -> Option<Pixbuf> {
    let bytes = glib::Bytes::from_static(include_bytes!("../aidycexplorer.png"));
    let stream = gio::MemoryInputStream::from_bytes(&bytes);
    Pixbuf::from_stream_at_scale(&stream, size, size, true, gio::Cancellable::NONE).ok()
}

fn icon(name: &str, size: gtk::IconSize) -> gtk::Image {
    gtk::Image::from_icon_name(Some(name), size)
}

pub fn icon_button(name: &str, tooltip: &str) -> gtk::Button {
    let button = gtk::Button::new();
    button.set_image(Some(&icon(name, gtk::IconSize::Button)));
    button.set_tooltip_text(Some(tooltip));
    button
}

fn icon_toggle(name: &str, tooltip: &str) -> gtk::ToggleButton {
    let button = gtk::ToggleButton::new();
    button.set_image(Some(&icon(name, gtk::IconSize::Button)));
    button.set_tooltip_text(Some(tooltip));
    button
}

fn linked(buttons: &[&gtk::Widget]) -> gtk::Box {
    let group = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    group.style_context().add_class("linked");
    for button in buttons {
        group.pack_start(*button, false, false, 0);
    }
    group
}

fn left_label(text: &str, class: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.style_context().add_class(class);
    label
}

fn scrolled(child: &impl IsA<gtk::Widget>, horizontal: gtk::PolicyType) -> gtk::ScrolledWindow {
    let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    scroll.set_policy(horizontal, gtk::PolicyType::Automatic);
    scroll.add(child);
    scroll
}

/// Reparte entre las columnas el hueco que GTK dejaría vacío a la derecha.
fn fill_width(view: &gtk::IconView) {
    view.set_column_spacing(ICON_GAP);
    view.connect_size_allocate(|view, area| {
        let Some(cell) = view.cell_rect(&row_path(0), None::<&gtk::CellRenderer>) else {
            return;
        };
        let gap = column_gap(area.width() - 2 * IconViewExt::margin(view), cell.width());
        if gap != view.column_spacing() {
            // Dentro del reparto GTK ignoraría el cambio; con esta prioridad va antes de pintar.
            let view = view.downgrade();
            glib::idle_add_local_full(glib::Priority::HIGH_IDLE, move || {
                if let Some(view) = view.upgrade() {
                    view.set_column_spacing(gap);
                }
                glib::ControlFlow::Break
            });
        }
    });
}

fn column_gap(width: i32, cell: i32) -> i32 {
    let columns = (width + ICON_GAP) / (cell + ICON_GAP).max(1);
    if columns < 2 {
        return ICON_GAP;
    }
    (width - columns * cell) / (columns - 1)
}

fn accept_files(widget: &impl IsA<gtk::Widget>, defaults: gtk::DestDefaults) {
    widget.drag_dest_set(defaults, &[], DragAction::COPY | DragAction::MOVE);
    widget.drag_dest_add_uri_targets();
}

fn row_path(index: usize) -> gtk::TreePath {
    gtk::TreePath::from_indicesv(&[index as i32])
}

fn row_index(path: &gtk::TreePath) -> usize {
    path.indices()[0] as usize
}

fn base_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

fn image_at(path: &Path, size: i32) -> Option<Pixbuf> {
    if !fs::is_image(path) || !path.is_file() {
        return None;
    }
    Pixbuf::from_file_at_scale(path, size, size, true).ok()
}

/// El icono propio de una carpeta, o el normal si no tiene o ya no se puede mostrar.
fn folder_icon_or_default(custom: Option<&str>) -> &str {
    let usable = |icon: &&str| {
        if icon.starts_with('/') {
            fs::is_image(Path::new(icon)) && Path::new(icon).is_file()
        } else {
            gtk::IconTheme::default().is_some_and(|theme| theme.has_icon(icon))
        }
    };
    custom.filter(usable).unwrap_or("folder")
}

fn icon_of(entry: &DirEntry) -> &str {
    if entry.is_dir {
        folder_icon_or_default(entry.icon.as_deref())
    } else {
        fs::icon_name(entry)
    }
}

/// Para la lista: las imágenes van ya reducidas, porque GTK las releería al pintar.
fn list_icon(icon: &str) -> gio::Icon {
    if icon.starts_with('/') {
        if let Some(image) = image_at(Path::new(icon), LIST_ICON) {
            return image.upcast();
        }
        return gio::ThemedIcon::new("folder").upcast();
    }
    gio::ThemedIcon::new(icon).upcast()
}

/// Muestra el diálogo, espera la respuesta y lo cierra.
pub fn run_dialog(dialog: &impl IsA<gtk::Dialog>) -> gtk::ResponseType {
    run_form(dialog, || ()).0
}

/// Como `run_dialog`, pero lee sus campos antes de cerrarlo: después están vacíos.
fn run_form<T>(dialog: &impl IsA<gtk::Dialog>, read: impl FnOnce() -> T) -> (gtk::ResponseType, T) {
    let response = dialog.run();
    let values = read();
    // SAFETY: el diálogo es nuestro y nadie lo usa después de cerrarlo.
    unsafe { dialog.upcast_ref::<gtk::Dialog>().destroy() };
    (response, values)
}

pub fn style_dialog(dialog: &impl IsA<gtk::Widget>) {
    dialog.style_context().add_class("aidycexplorer");
    dialog.style_context().add_class("explorer-dialog");
}

fn app_label(app: &gio::AppInfo) -> String {
    app.display_name().into()
}

/// Las que declaran el tipo, cuántas son, y detrás todas las demás por nombre: muchas
/// lo abren sin declararlo.
fn apps_for(content: &str) -> (Vec<gio::AppInfo>, usize) {
    let mut others: Vec<gio::AppInfo> = gio::AppInfo::all();
    others.retain(|app| app.should_show());
    others.sort_by_cached_key(|app| app_label(app).to_lowercase());
    let mut apps: Vec<gio::AppInfo> = Vec::new();
    let mut add = |candidates: Vec<gio::AppInfo>| {
        for app in candidates {
            let label = app_label(&app).to_lowercase();
            if !apps
                .iter()
                .any(|known| known.equal(&app) || app_label(known).to_lowercase() == label)
            {
                apps.push(app);
            }
        }
        apps.len()
    };
    add(gio::AppInfo::recommended_for_type(content));
    let suggested = add(gio::AppInfo::all_for_type(content));
    add(others);
    (apps, suggested)
}

fn gio_reason(error: glib::Error) -> Option<String> {
    // El usuario ya lo sabe: canceló, o el propio diálogo se lo explicó.
    let known = [
        gio::IOErrorEnum::FailedHandled,
        gio::IOErrorEnum::Cancelled,
        gio::IOErrorEnum::Pending,
        gio::IOErrorEnum::AlreadyMounted,
    ];
    (!known.iter().any(|kind| error.matches(*kind))).then(|| error.message().to_owned())
}

/// `mount` o `umount` de algo que ya está en /etc/fstab o en la tabla de montajes: primero
/// como el usuario y, si no puede, pidiendo la contraseña de administrador.
fn run_as_needed(
    program: &str,
    path: &Path,
    done: impl FnOnce(Result<(), Option<String>>) + 'static,
) {
    const SCRIPT: &str = r#""$0" -- "$1" 2>/dev/null || exec pkexec "$0" -- "$1""#;
    let flags = gio::SubprocessFlags::STDERR_PIPE | gio::SubprocessFlags::STDOUT_SILENCE;
    let argv = ["sh", "-c", SCRIPT, program].map(OsStr::new);
    let argv = [&argv[..], &[path.as_os_str()]].concat();
    match gio::SubprocessLauncher::new(flags).spawn(&argv) {
        Err(error) => done(Err(Some(error.to_string()))),
        Ok(process) => {
            let ended = process.clone();
            process.communicate_utf8_async(None, gio::Cancellable::NONE, move |output| {
                done(if ended.is_successful() {
                    Ok(())
                } else if ended.has_exited() && ended.exit_status() == 126 {
                    Err(None) // se cerró el diálogo de la contraseña
                } else {
                    let text = output.ok().and_then(|(_, stderr)| stderr);
                    Err(Some(text.unwrap_or_default().trim().to_owned()))
                });
            });
        }
    }
}

impl Explorer {
    fn new() -> Rc<Self> {
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.set_default_size(1180, 700);
        window.style_context().add_class("aidycexplorer");

        let text = glib::Type::STRING;
        let store = gtk::ListStore::new(&[
            gio::Icon::static_type(),
            text,
            text,
            text,
            text,
            Pixbuf::static_type(),
        ]);
        let list_view = gtk::TreeView::with_model(&store);
        list_view.set_enable_search(false);
        list_view.selection().set_mode(gtk::SelectionMode::Multiple);
        let columns = Self::build_columns(&list_view);

        let icon_view = gtk::IconView::with_model(&store);
        icon_view.set_pixbuf_column(COL_PIXBUF as i32);
        icon_view.set_text_column(COL_NAME as i32);
        icon_view.set_item_width(104);
        icon_view.set_item_padding(8);
        icon_view.set_row_spacing(6);
        IconViewExt::set_margin(&icon_view, 14);
        fill_width(&icon_view);
        icon_view.set_selection_mode(gtk::SelectionMode::Multiple);

        let preview_rows = ["Tamaño", "Contenido", "Modificado", "Ubicación"].map(|key| {
            let name = left_label(key, "meta-key");
            name.set_yalign(0.0);
            let value = left_label("", "meta-value");
            value.set_hexpand(true);
            value.set_line_wrap(true);
            value.set_line_wrap_mode(pango::WrapMode::WordChar);
            value.set_max_width_chars(22);
            value.set_selectable(true);
            value.set_can_focus(false);
            // Cada fila se muestra u oculta según lo seleccionado; show_all() no la toca.
            name.set_no_show_all(true);
            value.set_no_show_all(true);
            (name, value)
        });

        let places = gtk::ListBox::new();
        let explorer = Rc::new(Self {
            window,
            store,
            list_view,
            icon_view,
            columns,
            view_stack: gtk::Stack::new(),
            places_click: gtk::GestureMultiPress::new(&places),
            places,
            logo: gtk::Image::from_pixbuf(logo_pixbuf(30).as_ref()),
            back_button: icon_button("go-previous-symbolic", "Atrás (Alt+←)"),
            forward_button: icon_button("go-next-symbolic", "Adelante (Alt+→)"),
            up_button: icon_button("go-up-symbolic", "Carpeta superior (Alt+↑)"),
            home_group: linked(&[]),
            search: gtk::SearchEntry::new(),
            list_mode_button: icon_toggle("view-list-symbolic", "Vista de lista (Ctrl+1)"),
            icons_mode_button: icon_toggle("view-grid-symbolic", "Iconos grandes (Ctrl+2)"),
            hidden_button: icon_toggle("view-reveal-symbolic", "Mostrar archivos ocultos (Ctrl+H)"),
            new_folder_label: gtk::Label::new(Some("Nueva carpeta")),
            details_button: icon_toggle("view-dual-symbolic", "Panel de detalles (F9)"),
            pathbar: gtk::Stack::new(),
            crumbs: gtk::Box::new(gtk::Orientation::Horizontal, 0),
            path_entry: gtk::Entry::new(),
            empty_icon: gtk::Image::new(),
            empty_title: gtk::Label::new(None),
            empty_hint: gtk::Label::new(None),
            preview_box: gtk::Box::new(gtk::Orientation::Vertical, 8),
            preview_image: gtk::Image::new(),
            preview_kind: left_label("", "explorer-preview-kind"),
            preview_title: left_label("", "explorer-preview-title"),
            preview_meta: left_label(
                "Doble clic para reproducirlo aquí mismo.",
                "explorer-preview-meta",
            ),
            preview_rows,
            preview_actions: gtk::Box::new(gtk::Orientation::Horizontal, 8),
            preview_open: gtk::Button::with_label("Abrir"),
            preview_open_with: gtk::Button::with_label("Abrir con…"),
            sizes_button: gtk::Button::new(),
            status: gtk::Label::new(None),
            free_label: gtk::Label::new(None),
            free_bar: gtk::LevelBar::for_interval(0.0, 1.0),
            sizer: FolderSizer::new(fs::folder_size, |path| {
                glib::idle_add_once(move || {
                    if let Some(explorer) = EXPLORER.with_borrow(Weak::upgrade) {
                        explorer.on_folder_size(&path);
                    }
                });
            }),
            location: RefCell::new(Location::Folder(glib::home_dir())),
            entries: RefCell::default(),
            place_rows: RefCell::default(),
            volumes: gio::VolumeMonitor::get(),
            extraction: RefCell::default(),
            extract_queue: RefCell::default(),
            extract_box: gtk::Box::new(gtk::Orientation::Horizontal, 8),
            extract_spinner: gtk::Spinner::new(),
            extract_label: gtk::Label::new(None),
            history: RefCell::default(),
            view_mode: Cell::new(ViewMode::List),
            sort: Cell::new(Sort::Name),
            sort_desc: Cell::new(false),
            clipboard: RefCell::default(),
            pending_select: RefCell::default(),
            prefix: RefCell::default(),
            prefix_time: Cell::new(Instant::now()),
            prefix_button: gtk::Button::with_label(""),
            press_path: RefCell::default(),
            drop_dest: RefCell::default(),
            syncing: Cell::new(false),
            details_wanted: Cell::new(true),
            details_forced: Cell::new(false),
            layout_width: Cell::new(0),
            icons: RefCell::default(),
        });
        EXPLORER.set(Rc::downgrade(&explorer));
        explorer.build();
        explorer.connect_views();
        explorer.connect_drops();
        explorer.watch_disks();
        explorer.refresh_places();
        explorer
    }

    // --- Preferencias que se recuerdan --------------------------------------

    /// Deja la ventana como estaba la última vez y devuelve la última carpeta.
    fn restore_settings(&self) -> Option<String> {
        let keys = settings::load();
        let read = |key, default| keys.boolean(settings::VIEW, key).unwrap_or(default);
        if read("icons", false) {
            self.view_mode.set(ViewMode::Icons);
        }
        self.details_wanted.set(read("details", true));
        self.sort_desc.set(read("descending", false));
        let sort = keys.string(settings::VIEW, "sort").unwrap_or_default();
        if let Some((sort, _)) = SORT_NAMES.iter().find(|(_, name)| sort == *name) {
            self.sort.set(*sort);
        }
        self.sync(|| {
            let icons = self.view_mode.get() == ViewMode::Icons;
            self.list_mode_button.set_active(!icons);
            self.icons_mode_button.set_active(icons);
            self.details_button.set_active(self.details_wanted.get());
            self.hidden_button.set_active(read("hidden", false));
        });
        self.focus_view();
        keys.string(settings::VIEW, "folder").ok().map(Into::into)
    }

    /// Se guarda en cada cambio, para que un apagón o un cierre brusco no pierda nada.
    fn save_settings(&self) {
        let folder = match self.location() {
            Location::Trash => "trash://".into(),
            Location::Folder(path) => fs::uri_of(&path),
        };
        let saved = settings::edit(|keys| {
            keys.set_string(settings::VIEW, "folder", &folder);
            for (key, value) in [
                ("hidden", self.hidden_button.is_active()),
                ("details", self.details_wanted.get()),
                ("icons", self.view_mode.get() == ViewMode::Icons),
                ("descending", self.sort_desc.get()),
            ] {
                keys.set_boolean(settings::VIEW, key, value);
            }
            if let Some((_, name)) = SORT_NAMES.iter().find(|(sort, _)| *sort == self.sort.get()) {
                keys.set_string(settings::VIEW, "sort", name);
            }
        });
        if let Err(error) = saved {
            eprintln!("No se pudieron guardar las preferencias: {error}");
        }
    }

    // --- Construcción de la interfaz ----------------------------------------

    fn build_columns(list_view: &gtk::TreeView) -> Vec<(Sort, gtk::TreeViewColumn)> {
        [
            ("Nombre", COL_NAME, Sort::Name, 200),
            ("Tamaño", COL_SIZE, Sort::Size, 84),
            ("Tipo", COL_KIND, Sort::Kind, 120),
            ("Modificado", COL_MTIME, Sort::Mtime, 110),
        ]
        .map(|(title, column_id, sort, width)| {
            let column = gtk::TreeViewColumn::new();
            column.set_title(title);
            let renderer = gtk::CellRendererText::new();
            renderer.set_padding(8, 7);
            if sort == Sort::Name {
                renderer.set_ellipsize(pango::EllipsizeMode::End);
                let icon = gtk::CellRendererPixbuf::new();
                icon.set_padding(10, 4);
                icon.set_stock_size(gtk::IconSize::LargeToolbar);
                gtk::prelude::TreeViewColumnExt::pack_start(&column, &icon, false);
                gtk::prelude::TreeViewColumnExt::add_attribute(
                    &column,
                    &icon,
                    "gicon",
                    COL_ICON as i32,
                );
            } else {
                renderer.set_foreground(Some(MUTED));
            }
            if sort == Sort::Size {
                renderer.set_xalign(1.0);
            }
            gtk::prelude::TreeViewColumnExt::pack_start(&column, &renderer, true);
            gtk::prelude::TreeViewColumnExt::add_attribute(
                &column,
                &renderer,
                "text",
                column_id as i32,
            );
            column.set_resizable(true);
            column.set_expand(sort == Sort::Name);
            column.set_min_width(width);
            column.set_clickable(true);
            list_view.append_column(&column);
            (sort, column)
        })
        .into()
    }

    fn build(self: &Rc<Self>) {
        for (page, name) in [
            (
                scrolled(&self.list_view, gtk::PolicyType::Automatic).upcast::<gtk::Widget>(),
                "list",
            ),
            (
                scrolled(&self.icon_view, gtk::PolicyType::Automatic).upcast(),
                "icons",
            ),
            (self.build_empty_state().upcast(), "empty"),
        ] {
            self.view_stack.add_named(&page, name);
            // Un Stack ignora páginas ocultas; se muestran ya para poder cambiar antes de show_all().
            page.show_all();
        }

        self.places.set_header_func(Some(Box::new(|row, before| {
            // El nombre del widget guarda la sección de cada fila.
            let section = row.widget_name();
            if before.is_some_and(|before| before.widget_name() == section) {
                row.set_header(gtk::Widget::NONE);
            } else if row.header().is_none() {
                let header = left_label(&section.to_uppercase(), "places-header");
                header.set_ellipsize(pango::EllipsizeMode::End);
                header.show();
                row.set_header(Some(&header));
            }
        })));
        let sidebar = scrolled(&self.places, gtk::PolicyType::Never);
        sidebar.set_size_request(190, -1);
        sidebar.style_context().add_class("explorer-sidebar");

        self.build_preview();
        let center = gtk::Paned::new(gtk::Orientation::Horizontal);
        center.pack1(&self.view_stack, true, true);
        center.pack2(&self.preview_box, false, false);
        center.set_position(690);
        let pane = gtk::Paned::new(gtk::Orientation::Horizontal);
        pane.pack1(&sidebar, false, false);
        pane.pack2(&center, true, false);

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.pack_start(&self.build_toolbar(), false, false, 0);
        root.pack_start(&pane, true, true, 0);
        root.pack_start(&self.build_statusbar(), false, false, 0);
        self.window.add(&root);

        self.window.connect_key_press_event(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            Propagation::Proceed,
            move |_, event| this.on_key(event)
        ));
        self.window.connect_size_allocate(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, area| {
                if this.layout_width.replace(area.width()) != area.width() {
                    glib::idle_add_local_once(clone!(
                        #[weak]
                        this,
                        move || this.apply_compact_layout()
                    ));
                }
            }
        ));
    }

    fn on_click(self: &Rc<Self>, button: &gtk::Button, action: Action) {
        button.connect_clicked(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| action(&this)
        ));
    }

    /// Reacciona a un botón de dos estados, salvo cuando lo cambia el propio código.
    fn on_toggle(self: &Rc<Self>, button: &gtk::ToggleButton, action: fn(&Rc<Self>, bool)) {
        button.connect_toggled(clone!(
            #[weak(rename_to = this)]
            self,
            move |button| {
                if !this.syncing.get() {
                    action(&this, button.is_active());
                }
            }
        ));
    }

    fn build_toolbar(self: &Rc<Self>) -> gtk::Box {
        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        bar.style_context().add_class("explorer-toolbar");
        self.logo.set_margin_end(2);
        bar.pack_start(&self.logo, false, false, 0);

        self.on_click(&self.back_button, Self::back);
        self.on_click(&self.forward_button, Self::forward);
        self.on_click(&self.up_button, Self::up);
        let navigation = [&self.back_button, &self.forward_button, &self.up_button]
            .map(|button| button.upcast_ref());
        bar.pack_start(&linked(&navigation), false, false, 0);
        let home = icon_button("go-home-symbolic", "Carpeta personal");
        self.on_click(&home, Self::home);
        let refresh = icon_button("view-refresh-symbolic", "Actualizar (F5)");
        self.on_click(&refresh, Self::refresh);
        self.home_group.pack_start(&home, false, false, 0);
        self.home_group.pack_start(&refresh, false, false, 0);
        bar.pack_start(&self.home_group, false, false, 0);

        self.build_pathbar();
        bar.pack_start(&self.pathbar, true, true, 0);

        self.search
            .set_placeholder_text(Some("Buscar en esta carpeta"));
        self.search.set_tooltip_text(Some("Buscar (Ctrl+F)"));
        self.search.set_width_chars(8);
        self.search.set_max_width_chars(18);
        self.search.connect_search_changed(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.reload()
        ));
        bar.pack_start(&self.search, false, false, 0);

        self.on_toggle(&self.list_mode_button, |this, _| {
            this.set_view_mode(ViewMode::List)
        });
        self.on_toggle(&self.icons_mode_button, |this, _| {
            this.set_view_mode(ViewMode::Icons)
        });
        let modes = [
            self.list_mode_button.upcast_ref(),
            self.icons_mode_button.upcast_ref(),
        ];
        bar.pack_start(&linked(&modes), false, false, 0);

        self.on_toggle(&self.hidden_button, |this, _| this.reload());
        bar.pack_start(&self.hidden_button, false, false, 0);

        let new_folder = gtk::Button::new();
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        content.pack_start(
            &icon("folder-new-symbolic", gtk::IconSize::Button),
            false,
            false,
            0,
        );
        content.pack_start(&self.new_folder_label, false, false, 0);
        new_folder.add(&content);
        new_folder.set_tooltip_text(Some("Crear una carpeta aquí (Ctrl+Mayús+N)"));
        self.on_click(&new_folder, Self::new_folder);
        bar.pack_start(&new_folder, false, false, 0);

        self.details_button.set_active(true);
        self.on_toggle(&self.details_button, |this, wanted| {
            this.details_wanted.set(wanted);
            // Pedido a mano en una ventana angosta: se respeta hasta que vuelva a ensancharse.
            this.details_forced.set(wanted && this.is_narrow());
            this.preview_box.set_visible(wanted);
            this.save_settings();
        });
        bar.pack_start(&self.details_button, false, false, 0);
        bar
    }

    /// Migas para volver a cualquier carpeta; Ctrl+L o el lápiz las cambia por un campo.
    fn build_pathbar(self: &Rc<Self>) {
        let holder = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        holder.style_context().add_class("explorer-pathbar");
        // Las migas pueden encogerse: se recortan por la izquierda y la actual sigue visible.
        let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        scroll.set_policy(gtk::PolicyType::External, gtk::PolicyType::Never);
        scroll.set_propagate_natural_width(true);
        scroll.set_min_content_width(60);
        scroll.add(&self.crumbs);
        scroll.hadjustment().connect_changed(|adjustment| {
            adjustment.set_value(adjustment.upper() - adjustment.page_size());
        });
        holder.pack_start(&scroll, false, true, 0);
        let filler = gtk::EventBox::new();
        filler.set_visible_window(false);
        filler.connect_button_press_event(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            Propagation::Proceed,
            move |_, _| {
                this.edit_path();
                Propagation::Stop
            }
        ));
        holder.pack_start(&filler, true, true, 0);
        let edit = gtk::Button::new();
        edit.set_image(Some(&icon("document-edit-symbolic", gtk::IconSize::Menu)));
        edit.set_tooltip_text(Some("Escribir una ruta (Ctrl+L)"));
        edit.set_relief(gtk::ReliefStyle::None);
        edit.style_context().add_class("crumb-edit");
        self.on_click(&edit, Self::edit_path);
        holder.pack_end(&edit, false, false, 0);

        self.path_entry.set_hexpand(true);
        self.path_entry.set_width_chars(6);
        self.path_entry
            .set_placeholder_text(Some("Escribe una ruta y pulsa Intro"));
        self.path_entry.connect_activate(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.go_to_typed_path()
        ));
        self.path_entry.connect_focus_out_event(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            Propagation::Proceed,
            move |_, _| {
                this.show_crumbs();
                Propagation::Proceed
            }
        ));

        self.pathbar.set_hexpand(true);
        self.pathbar.add_named(&holder, "crumbs");
        self.pathbar.add_named(&self.path_entry, "entry");
    }

    fn build_empty_state(self: &Rc<Self>) -> gtk::EventBox {
        let content = gtk::Box::new(gtk::Orientation::Vertical, 10);
        content.set_valign(gtk::Align::Center);
        content.set_halign(gtk::Align::Center);
        self.empty_title.style_context().add_class("empty-title");
        self.empty_hint.style_context().add_class("empty-hint");
        self.empty_hint.set_justify(gtk::Justification::Center);
        self.empty_hint.set_line_wrap(true);
        content.pack_start(&self.empty_icon, false, false, 0);
        content.pack_start(&self.empty_title, false, false, 0);
        content.pack_start(&self.empty_hint, false, false, 0);
        // Se puede soltar archivos y abrir el menú aunque no haya nada.
        let events = gtk::EventBox::new();
        events.style_context().add_class("explorer-empty");
        events.add(&content);
        events.connect_button_press_event(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            Propagation::Proceed,
            move |_, event| {
                if event.button() != 3 {
                    return Propagation::Proceed;
                }
                this.popup(event);
                Propagation::Stop
            }
        ));
        accept_files(&events, gtk::DestDefaults::ALL);
        events.connect_drag_motion(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            false,
            move |_, context, _, _, time| {
                let action = if this.in_trash() {
                    NO_ACTION
                } else {
                    this.drop_action(context, false)
                };
                context.drag_status(action, time);
                true
            }
        ));
        events.connect_drag_data_received(clone!(
            #[weak(rename_to = this)]
            self,
            move |widget, context, _, _, data, _, _| {
                widget.stop_signal_emission_by_name("drag-data-received");
                if !this.in_trash() {
                    let moved = context.selected_action() == DragAction::MOVE;
                    this.transfer_later(fs::paths_from_uris(&data.uris()), this.location(), moved);
                }
            }
        ));
        events
    }

    fn build_preview(self: &Rc<Self>) {
        self.preview_image.set_halign(gtk::Align::Center);
        self.preview_image.set_valign(gtk::Align::Center);
        let frame = gtk::Box::new(gtk::Orientation::Vertical, 0);
        frame.style_context().add_class("explorer-preview-frame");
        frame.set_size_request(-1, 200);
        frame.pack_start(&self.preview_image, true, true, 0);

        self.preview_title.set_line_wrap(true);
        self.preview_title
            .set_line_wrap_mode(pango::WrapMode::WordChar);
        self.preview_title.set_max_width_chars(26);
        self.preview_title.set_selectable(true);
        self.preview_title.set_can_focus(false);
        self.preview_meta.set_line_wrap(true);
        self.preview_meta.set_max_width_chars(28);

        let grid = gtk::Grid::new();
        grid.set_column_spacing(12);
        grid.set_row_spacing(6);
        for (row, (name, value)) in self.preview_rows.iter().enumerate() {
            grid.attach(name, 0, row as i32, 1, 1);
            grid.attach(value, 1, row as i32, 1, 1);
        }

        self.preview_open
            .style_context()
            .add_class("suggested-action");
        self.on_click(&self.preview_open, Self::open_selected);
        self.on_click(&self.preview_open_with, Self::open_with_selected);
        self.preview_actions.set_homogeneous(true);
        self.preview_actions
            .pack_start(&self.preview_open, true, true, 0);
        self.preview_actions
            .pack_start(&self.preview_open_with, true, true, 0);

        let sizes = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        sizes.set_halign(gtk::Align::Center);
        sizes.pack_start(
            &icon("drive-harddisk-symbolic", gtk::IconSize::Button),
            false,
            false,
            0,
        );
        sizes.pack_start(
            &gtk::Label::new(Some("Ver cuánto pesan las carpetas")),
            false,
            false,
            0,
        );
        self.sizes_button.add(&sizes);
        self.sizes_button.set_tooltip_text(Some(
            "Calcula el tamaño de cada carpeta de aquí, sin bloquear la ventana",
        ));
        self.on_click(&self.sizes_button, Self::measure_all_folders);

        let preview = &self.preview_box;
        preview.style_context().add_class("explorer-preview");
        preview.set_size_request(270, -1);
        preview.pack_start(&frame, false, false, 0);
        preview.pack_start(&self.preview_kind, false, false, 6);
        preview.pack_start(&self.preview_title, false, false, 0);
        preview.pack_start(&self.preview_meta, false, false, 0);
        preview.pack_start(&grid, false, false, 6);
        preview.pack_end(&self.preview_actions, false, false, 0);
        preview.pack_end(&self.sizes_button, false, false, 0);
        // Su visibilidad depende de la selección: show_all() no debe tocarlos.
        self.preview_open.show();
        self.preview_open_with.show();
        sizes.show_all();
        self.preview_actions.set_no_show_all(true);
        self.preview_meta.set_no_show_all(true);
        self.sizes_button.set_no_show_all(true);
    }

    fn build_statusbar(self: &Rc<Self>) -> gtk::Box {
        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        bar.style_context().add_class("explorer-statusbar");
        self.status.set_xalign(0.0);
        self.status.set_ellipsize(pango::EllipsizeMode::End);
        self.free_label.set_ellipsize(pango::EllipsizeMode::End);
        self.free_label.style_context().add_class("explorer-free");
        self.free_bar.set_size_request(110, -1);
        self.free_bar.set_valign(gtk::Align::Center);
        self.free_bar.remove_offset_value(Some("low"));
        self.free_bar.remove_offset_value(Some("high"));
        // Cada nombre vale *hasta* su valor: rojo («full») solo a partir del 92 %.
        self.free_bar.add_offset_value("ok", 0.92);
        self.free_bar.add_offset_value("full", 1.0);
        self.free_label.set_no_show_all(true);
        self.free_bar.set_no_show_all(true);
        bar.pack_start(&self.status, true, true, 0);
        self.prefix_button
            .set_tooltip_text(Some("Quitar el filtro (Esc)"));
        self.prefix_button.set_focus_on_click(false);
        self.prefix_button.set_no_show_all(true);
        self.on_click(&self.prefix_button, |this| {
            this.filter_prefix(String::new())
        });
        bar.pack_start(&self.prefix_button, false, false, 0);
        bar.pack_end(&self.free_bar, false, false, 0);
        bar.pack_end(&self.free_label, false, false, 0);

        self.extract_label
            .set_ellipsize(pango::EllipsizeMode::Middle);
        self.extract_label.set_max_width_chars(36);
        let cancel = gtk::Button::with_label("Cancelar");
        cancel.set_tooltip_text(Some("Cancelar la extracción"));
        self.on_click(&cancel, Self::cancel_extractions);
        self.extract_box
            .pack_start(&self.extract_spinner, false, false, 0);
        self.extract_box
            .pack_start(&self.extract_label, false, false, 0);
        self.extract_box.pack_start(&cancel, false, false, 0);
        self.extract_box.show_all();
        self.extract_box.hide();
        self.extract_box.set_no_show_all(true);
        bar.pack_end(&self.extract_box, false, false, 0);
        bar
    }

    fn connect_views(self: &Rc<Self>) {
        for (sort, column) in &self.columns {
            let sort = *sort;
            column.connect_clicked(clone!(
                #[weak(rename_to = this)]
                self,
                move |_| {
                    this.sort_desc
                        .set(this.sort.replace(sort) == sort && !this.sort_desc.get());
                    this.reload();
                }
            ));
        }
        self.list_view.connect_row_activated(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, path, _| this.activate(path)
        ));
        self.icon_view.connect_item_activated(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, path| this.activate(path)
        ));
        self.list_view.selection().connect_changed(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.on_selection_changed()
        ));
        self.icon_view.connect_selection_changed(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.on_selection_changed()
        ));
        self.list_view.connect_button_press_event(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            Propagation::Proceed,
            move |_, event| this.on_list_button_press(event)
        ));
        self.list_view.connect_button_release_event(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            Propagation::Proceed,
            move |view, event| {
                let Some(path) = this.press_path.take().filter(|_| event.button() == 1) else {
                    return Propagation::Proceed;
                };
                view.selection().unselect_all();
                view.selection().select_path(&path);
                gtk::prelude::TreeViewExt::set_cursor(
                    view,
                    &path,
                    None::<&gtk::TreeViewColumn>,
                    false,
                );
                Propagation::Stop
            }
        ));
        self.icon_view.connect_button_press_event(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            Propagation::Proceed,
            move |view, event| {
                if event.button() != 3 {
                    return Propagation::Proceed;
                }
                let (x, y) = event.position();
                if let Some(path) = view
                    .path_at_pos(x as i32, y as i32)
                    .filter(|path| !view.path_is_selected(path))
                {
                    view.unselect_all();
                    view.select_path(&path);
                }
                this.popup(event);
                Propagation::Stop
            }
        ));
        self.places_click.set_button(3);
        self.places_click.connect_pressed(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, _, _, y| this.places_popup(y as i32)
        ));
        self.places.connect_row_activated(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, row| {
                let target = this.place_at(Some(row));
                if let Some(target) = target {
                    this.navigate(target, None);
                } else if let Some((label, disk)) = this.disk_at(row) {
                    this.use_disk(&label, disk);
                    this.mark_place();
                }
            }
        ));
    }

    // --- Ventanas angostas: se esconde lo accesorio -------------------------

    fn is_narrow(&self) -> bool {
        (1..NARROW).contains(&self.layout_width.get())
    }

    fn apply_compact_layout(&self) {
        let width = self.layout_width.get();
        let narrow = self.is_narrow();
        if !narrow {
            self.details_forced.set(false);
        }
        self.new_folder_label.set_visible(width >= 1080);
        self.logo.set_visible(!narrow);
        self.free_bar
            .set_visible(!narrow && self.free_label.is_visible());
        self.home_group.set_visible(width >= 760);
        let details = self.details_wanted.get() && (!narrow || self.details_forced.get());
        self.preview_box.set_visible(details);
        self.sync(|| self.details_button.set_active(details));
    }

    /// Cambia botones o selección sin que cuente como un gesto del usuario.
    fn sync(&self, change: impl FnOnce()) {
        let before = self.syncing.replace(true);
        change();
        self.syncing.set(before);
    }

    // --- Dónde estamos ------------------------------------------------------

    fn location(&self) -> Location {
        self.location.borrow().clone()
    }

    fn in_trash(&self) -> bool {
        *self.location.borrow() == Location::Trash
    }

    fn folder(&self) -> PathBuf {
        match &*self.location.borrow() {
            Location::Trash => fs::trash_files(),
            Location::Folder(path) => path.clone(),
        }
    }

    /// Va a otro sitio y lo apunta en el historial.
    fn navigate(self: &Rc<Self>, target: Location, select: Option<PathBuf>) {
        {
            let mut history = self.history.borrow_mut();
            let keep = history.index + 1;
            history.visited.truncate(keep);
            if history.visited.last() != Some(&target) {
                history.visited.push(target.clone());
            }
            history.index = history.visited.len() - 1;
        }
        self.show(target, select);
    }

    fn travel(self: &Rc<Self>, step: isize) {
        let target = {
            let mut history = self.history.borrow_mut();
            let Some(index) = history.index.checked_add_signed(step) else {
                return;
            };
            let Some(target) = history.visited.get(index).cloned() else {
                return;
            };
            history.index = index;
            target
        };
        self.show(target, None);
    }

    fn show(self: &Rc<Self>, target: Location, select: Option<PathBuf>) {
        self.location.replace(target);
        self.prefix.take();
        self.pending_select.replace(select);
        let mut actions = DragAction::COPY;
        if !self.in_trash() {
            actions |= DragAction::MOVE | DragAction::LINK;
        }
        for view in [
            self.list_view.upcast_ref::<gtk::Widget>(),
            self.icon_view.upcast_ref(),
        ] {
            view.drag_source_set(ModifierType::BUTTON1_MASK, &[], actions);
            view.drag_source_add_uri_targets();
        }
        self.sizer.reset();
        self.reload();
        let (index, last) = {
            let history = self.history.borrow();
            (history.index, history.visited.len() - 1)
        };
        self.back_button.set_sensitive(index > 0);
        self.forward_button.set_sensitive(index < last);
        self.up_button
            .set_sensitive(self.in_trash() || self.folder().parent().is_some());
    }

    fn back(self: &Rc<Self>) {
        self.travel(-1);
    }

    fn forward(self: &Rc<Self>) {
        self.travel(1);
    }

    fn up(self: &Rc<Self>) {
        if self.in_trash() {
            self.home();
        } else if let Some(parent) = self.folder().parent() {
            self.navigate(Location::Folder(parent.into()), None);
        }
    }

    fn home(self: &Rc<Self>) {
        self.navigate(Location::Folder(glib::home_dir()), None);
    }

    fn refresh(self: &Rc<Self>) {
        self.refresh_places();
        self.files_changed();
    }

    /// Tras copiar, mover o borrar: los tamaños ya medidos pueden no valer.
    fn files_changed(self: &Rc<Self>) {
        self.sizer.forget();
        self.reload();
    }

    // --- Barra de ruta ------------------------------------------------------

    fn path_text(&self) -> String {
        if self.in_trash() {
            "trash://".into()
        } else {
            self.folder().display().to_string()
        }
    }

    fn edit_path(self: &Rc<Self>) {
        self.path_entry.set_text(&self.path_text());
        self.pathbar.set_visible_child_name("entry");
        self.path_entry.grab_focus();
        self.path_entry.select_region(0, -1);
    }

    fn show_crumbs(&self) {
        self.pathbar.set_visible_child_name("crumbs");
    }

    fn go_to_typed_path(self: &Rc<Self>) {
        match fs::parse_location(&self.path_entry.text(), &self.folder()) {
            Ok(Location::Folder(path)) if path.is_file() => {
                let parent = path.parent().unwrap_or(Path::new("/")).to_path_buf();
                self.navigate(Location::Folder(parent), Some(path));
            }
            Ok(target) => self.navigate(target, None),
            Err(error) => self.error(&error.to_string()),
        }
    }

    fn update_pathbar(self: &Rc<Self>) {
        for child in self.crumbs.children() {
            self.crumbs.remove(&child);
        }
        // Texto, carpeta a la que lleva e icono.
        let mut parts: Vec<(String, Option<PathBuf>, Option<&str>)> = Vec::new();
        if self.in_trash() {
            parts.push(("Papelera".into(), None, Some("user-trash-symbolic")));
        } else {
            let (current, home) = (self.folder(), glib::home_dir());
            let (mut base, rest) = match current.strip_prefix(&home) {
                Ok(rest) => {
                    parts.push((
                        "Inicio".into(),
                        Some(home.clone()),
                        Some("user-home-symbolic"),
                    ));
                    (home, rest)
                }
                Err(_) => {
                    parts.push((
                        "Equipo".into(),
                        Some("/".into()),
                        Some("drive-harddisk-symbolic"),
                    ));
                    (
                        PathBuf::from("/"),
                        current.strip_prefix("/").unwrap_or(&current),
                    )
                }
            };
            for segment in rest {
                base.push(segment);
                parts.push((
                    segment.to_string_lossy().into_owned(),
                    Some(base.clone()),
                    None,
                ));
            }
        }
        // Muchas carpetas: se conserva la raíz y las dos últimas.
        if parts.len() > 4 {
            parts.splice(1..parts.len() - 2, [("…".into(), None, None)]);
        }
        let last = parts.len() - 1;
        for (index, (label, target, icon_name)) in parts.into_iter().enumerate() {
            if index > 0 {
                self.crumbs
                    .pack_start(&left_label("›", "crumb-sep"), false, false, 2);
            }
            let button = gtk::Button::new();
            button.set_relief(gtk::ReliefStyle::None);
            button.style_context().add_class("crumb");
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            if let Some(name) = icon_name {
                content.pack_start(&icon(name, gtk::IconSize::Menu), false, false, 0);
            }
            let text = gtk::Label::new(Some(&label));
            if index == last {
                button.style_context().add_class("current");
            } else if index > 0 {
                // Solo las carpetas intermedias se recortan; la raíz y la actual se leen enteras.
                text.set_ellipsize(pango::EllipsizeMode::Middle);
                text.set_width_chars(label.chars().count().min(6) as i32);
                text.set_max_width_chars(18);
            }
            content.pack_start(&text, false, false, 0);
            button.add(&content);
            if let Some(target) = target {
                button.set_tooltip_text(Some(&target.display().to_string()));
                button.connect_clicked(clone!(
                    #[weak(rename_to = this)]
                    self,
                    move |_| {
                        this.navigate(Location::Folder(target.clone()), None);
                    }
                ));
            } else if index > 0 {
                button.set_tooltip_text(Some("Ver la ruta completa"));
                self.on_click(&button, Self::edit_path);
            }
            self.crumbs.pack_start(&button, false, false, 0);
        }
        self.crumbs.show_all();
        self.show_crumbs();
    }

    // --- Lugares ------------------------------------------------------------

    fn refresh_places(self: &Rc<Self>) {
        for child in self.places.children() {
            self.places.remove(&child);
        }
        self.place_rows.borrow_mut().clear();
        let mut sections = settings::sections(&settings::load()).into_iter();
        let Section { name, folders } = sections.next().expect("siempre hay una sección");
        for (label, path) in fs::user_places() {
            let icon = match label {
                "Inicio" => "user-home-symbolic",
                "Escritorio" => "user-desktop-symbolic",
                "Documentos" => "folder-documents-symbolic",
                "Descargas" => "folder-download-symbolic",
                "Imágenes" => "folder-pictures-symbolic",
                "Música" => "folder-music-symbolic",
                _ => "folder-videos-symbolic",
            };
            let tooltip = path.display().to_string();
            self.add_place(label, Location::Folder(path), icon, &name, &tooltip);
        }
        self.add_place(
            "Papelera",
            Location::Trash,
            "user-trash-symbolic",
            &name,
            "Archivos borrados",
        );
        self.add_pins(&name, folders);
        for Section { name, folders } in sections {
            if folders.is_empty() {
                self.add_empty_section(&name);
            }
            self.add_pins(&name, folders);
        }
        let root = Location::Folder("/".into());
        self.add_place(
            "Equipo",
            root,
            "drive-harddisk-symbolic",
            DEVICES,
            "Sistema de archivos",
        );
        self.add_disks();
        self.places.show_all();
        self.mark_place();
    }

    fn add_disks(self: &Rc<Self>) {
        const DISK: &str = "drive-harddisk-symbolic";
        let read = |path| std::fs::read(path).unwrap_or_default();
        let table = read(disks::MOUNTS);
        let system = disks::mounted(&table);
        let skip = [PathBuf::from("/"), "/home".into(), glib::home_dir()];

        let mut shown: Vec<PathBuf> = Vec::new();
        for mount in self.volumes.mounts() {
            let Some(path) = mount.root().path() else {
                continue;
            };
            if mount.is_shadowed() || skip.contains(&path) {
                continue;
            }
            let disk =
                (mount.can_eject() || mount.can_unmount()).then(|| Disk::Eject(mount.clone()));
            let icon = "drive-removable-media-symbolic";
            self.add_disk(
                &mount.name(),
                Some(&path),
                icon,
                &path.display().to_string(),
                disk,
            );
            shown.push(path);
        }
        for disk in &system {
            if !shown.contains(&disk.path) {
                let tooltip = format!("{}\n{}", disk.path.display(), disk.device.display());
                let action = Some(Disk::EjectSystem(disk.path.clone()));
                self.add_disk(
                    &base_name(&disk.path),
                    Some(&disk.path),
                    DISK,
                    &tooltip,
                    action,
                );
            }
        }

        let real = |device: &Path| device.canonicalize().unwrap_or_else(|_| device.into());
        let mut offered: Vec<PathBuf> = system.iter().map(|disk| real(&disk.device)).collect();
        for volume in self.volumes.volumes() {
            let device = volume
                .identifier("unix-device")
                .map(|device| real(Path::new(device.as_str())));
            if volume.get_mount().is_some()
                || !volume.can_mount()
                || device
                    .as_ref()
                    .is_some_and(|device| offered.contains(device))
            {
                continue;
            }
            let tooltip = "Sin montar: clic para montarlo y abrirlo";
            self.add_disk(
                &volume.name(),
                None,
                DISK,
                tooltip,
                Some(Disk::Mount(volume.clone())),
            );
            offered.extend(device);
        }
        for disk in disks::pending(&read("/etc/fstab"), &table, Path::exists) {
            if !offered.contains(&real(&disk.device)) {
                let tooltip = format!("Sin montar: clic para montarlo en {}", disk.path.display());
                let action = Some(Disk::MountSystem(disk.path.clone()));
                self.add_disk(&base_name(&disk.path), None, DISK, &tooltip, action);
            }
        }
    }

    fn add_disk(
        self: &Rc<Self>,
        label: &str,
        path: Option<&Path>,
        icon_name: &str,
        tooltip: &str,
        disk: Option<Disk>,
    ) {
        let target = path.map(|path| Location::Folder(path.into()));
        let content = self.add_place(label, target, icon_name, DEVICES, tooltip);
        if path.is_none() {
            content.style_context().add_class("unmounted");
        } else if let Some(disk) = disk.clone() {
            let eject = icon_button("media-eject-symbolic", &format!("Expulsar {label}"));
            eject.style_context().add_class("eject");
            let label = label.to_owned();
            eject.connect_clicked(clone!(
                #[weak(rename_to = this)]
                self,
                move |_| this.use_disk(&label, disk.clone())
            ));
            content.pack_end(&eject, false, false, 0);
        }
        if let Some(place) = self.place_rows.borrow_mut().last_mut() {
            place.disk = disk;
        }
    }

    fn disk_at(&self, row: &gtk::ListBoxRow) -> Option<(String, Disk)> {
        let index = usize::try_from(row.index()).ok()?;
        let disk = self.place_rows.borrow().get(index)?.disk.clone()?;
        let label = match &disk {
            Disk::Eject(mount) => mount.name().into(),
            Disk::Mount(volume) => volume.name().into(),
            Disk::EjectSystem(path) | Disk::MountSystem(path) => base_name(path),
        };
        Some((label, disk))
    }

    /// Los discos aparecen y desaparecen de la barra al conectarlos o montarlos.
    fn watch_disks(self: &Rc<Self>) {
        let refresh = clone!(
            #[weak(rename_to = this)]
            self,
            move || this.refresh_places()
        );
        let again = refresh.clone();
        self.volumes.connect_mount_added(move |_, _| again());
        let again = refresh.clone();
        self.volumes.connect_mount_removed(move |_, _| again());
        let again = refresh.clone();
        self.volumes.connect_volume_added(move |_, _| again());
        let again = refresh.clone();
        self.volumes.connect_volume_removed(move |_, _| again());
        // Lo de /mnt no pasa por GVfs.
        // shortcut: se compara cada 2 s; el núcleo puede avisar, pero glib-rs no lo expone.
        let read = || std::fs::read(disks::MOUNTS).unwrap_or_default();
        let mut before = read();
        glib::timeout_add_seconds_local(2, move || {
            let now = read();
            if now != before {
                before = now;
                refresh();
            }
            glib::ControlFlow::Continue
        });
    }

    /// Monta el disco y lo abre, o lo expulsa si ya estaba montado.
    fn use_disk(self: &Rc<Self>, label: &str, disk: Disk) {
        let operation = gtk::MountOperation::new(Some(&self.window));
        let this = Rc::downgrade(self);
        let name = label.to_owned();
        match disk {
            Disk::Mount(volume) => {
                self.status.set_text(&format!("Montando {label}…"));
                let mounted = volume.clone();
                volume.mount(
                    gio::MountMountFlags::NONE,
                    Some(&operation),
                    gio::Cancellable::NONE,
                    move |result| {
                        if let Some(this) = this.upgrade() {
                            let path = mounted.get_mount().and_then(|mount| mount.root().path());
                            this.on_mounted(&name, path, result.map_err(gio_reason));
                        }
                    },
                );
            }
            Disk::MountSystem(path) => {
                self.status.set_text(&format!("Montando {label}…"));
                run_as_needed("mount", &path.clone(), move |result| {
                    if let Some(this) = this.upgrade() {
                        this.on_mounted(&name, Some(path), result);
                    }
                });
            }
            Disk::Eject(mount) => {
                self.leave(mount.root().path());
                let eject = mount.can_eject();
                let done = move |result: Result<(), glib::Error>| {
                    if let Some(this) = this.upgrade() {
                        this.on_ejected(&name, eject, result.map_err(gio_reason));
                    }
                };
                let flags = gio::MountUnmountFlags::NONE;
                let (operation, none) = (Some(&operation), gio::Cancellable::NONE);
                if eject {
                    mount.eject_with_operation(flags, operation, none, done);
                } else {
                    mount.unmount_with_operation(flags, operation, none, done);
                }
            }
            Disk::EjectSystem(path) => {
                self.leave(Some(path.clone()));
                run_as_needed("umount", &path, move |result| {
                    if let Some(this) = this.upgrade() {
                        this.on_ejected(&name, false, result);
                    }
                });
            }
        }
    }

    /// Estar dentro de un disco impide expulsarlo.
    fn leave(self: &Rc<Self>, disk: Option<PathBuf>) {
        if !self.in_trash() && disk.is_some_and(|disk| self.folder().starts_with(disk)) {
            self.home();
        }
    }

    /// El error es `None` si no hay nada que contarle al usuario.
    fn on_mounted(
        self: &Rc<Self>,
        label: &str,
        path: Option<PathBuf>,
        result: Result<(), Option<String>>,
    ) {
        self.refresh_places();
        self.update_status();
        match (result, path) {
            (Ok(()), Some(path)) => self.navigate(Location::Folder(path), None),
            (Err(Some(error)), _) => self.error(&format!("No se pudo montar {label}:\n{error}")),
            _ => {}
        }
    }

    fn on_ejected(self: &Rc<Self>, label: &str, unplug: bool, result: Result<(), Option<String>>) {
        self.refresh_places();
        match result {
            Ok(()) if unplug => self
                .status
                .set_text(&format!("Ya puedes desconectar {label}")),
            Ok(()) => self.status.set_text(&format!("{label} está desmontado")),
            Err(Some(error)) => self.error(&format!("No se pudo expulsar {label}:\n{error}")),
            Err(None) => {}
        }
    }

    /// Devuelve el contenido de la fila, por si hay que añadirle algo.
    fn add_place(
        &self,
        label: &str,
        target: impl Into<Option<Location>>,
        icon_name: &str,
        section: &str,
        tooltip: &str,
    ) -> gtk::Box {
        self.place_rows.borrow_mut().push(Place {
            target: target.into(),
            pinned: false,
            disk: None,
        });
        let row = gtk::ListBoxRow::new();
        row.set_widget_name(section);
        row.set_tooltip_text(Some(tooltip));
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        content.pack_start(&icon(icon_name, gtk::IconSize::Menu), false, false, 0);
        let text = gtk::Label::new(Some(label));
        text.set_xalign(0.0);
        text.set_ellipsize(pango::EllipsizeMode::End);
        content.pack_start(&text, true, true, 0);
        row.add(&content);
        self.places.add(&row);
        content
    }

    fn add_pins(&self, section: &str, folders: Vec<PathBuf>) {
        for path in folders {
            let label = base_name(&path);
            let tooltip = path.display().to_string();
            let target = Location::Folder(path);
            self.add_place(&label, target, "folder-symbolic", section, &tooltip);
            if let Some(place) = self.place_rows.borrow_mut().last_mut() {
                place.pinned = true;
            }
        }
    }

    /// El título de una sección cuelga de su primera fila, así que necesita al menos una.
    fn add_empty_section(&self, section: &str) {
        self.place_rows.borrow_mut().push(Place {
            target: None,
            pinned: false,
            disk: None,
        });
        let row = gtk::ListBoxRow::new();
        row.set_widget_name(section);
        row.set_activatable(false);
        row.set_selectable(false);
        row.set_tooltip_text(Some("Clic derecho en una carpeta → Anclar en"));
        row.add(&left_label("Vacía", "places-empty"));
        self.places.add(&row);
    }

    fn place_at(&self, row: Option<&gtk::ListBoxRow>) -> Option<Location> {
        let index = usize::try_from(row?.index()).ok()?;
        self.place_rows.borrow().get(index)?.target.clone()
    }

    /// Guarda un cambio de la barra lateral y la vuelve a pintar.
    fn change_places(self: &Rc<Self>, change: impl FnOnce(&mut Vec<Section>)) {
        if let Err(error) = settings::edit_sections(change) {
            self.error(&format!("No se pudo guardar la barra lateral:\n{error}"));
        }
        self.refresh_places();
    }

    /// Pide el nombre de una sección; `current` es el que tiene si ya existe.
    fn ask_section(&self, title: &str, current: &str) -> Option<String> {
        let name = self.prompt(title, "Nombre de la sección:", current, false)?;
        let name = name.trim();
        if name.is_empty() || name == current {
            return None;
        }
        let taken = settings::sections(&settings::load())
            .into_iter()
            .map(|section| section.name)
            .chain([DEVICES.into()])
            .filter(|known| known != current)
            .any(|known| known.to_lowercase() == name.to_lowercase());
        if taken {
            self.error(&format!("Ya hay una sección «{name}»"));
            return None;
        }
        Some(name.into())
    }

    /// «Anclar en ▸»: las secciones donde aún no está la carpeta y crear otra.
    fn pin_item(self: &Rc<Self>, label: &str, folder: &Path) -> gtk::MenuItem {
        let menu = gtk::Menu::new();
        for section in settings::sections(&settings::load()) {
            if section.folders.iter().any(|known| known == folder) {
                continue;
            }
            let folder = folder.to_owned();
            let name = section.name.clone();
            self.menu_action(&menu, &section.name, move |this| {
                this.change_places(|all| settings::pin(all, &folder, Some(&name)));
            });
        }
        if !menu.children().is_empty() {
            menu.append(&gtk::SeparatorMenuItem::new());
        }
        let folder = folder.to_owned();
        self.menu_action(&menu, "Nueva sección…", move |this| {
            if let Some(name) = this.ask_section("Nueva sección", "") {
                this.change_places(|all| settings::pin(all, &folder, Some(&name)));
            }
        });
        let item = gtk::MenuItem::with_label(label);
        item.set_submenu(Some(&menu));
        item
    }

    fn menu_action(
        self: &Rc<Self>,
        menu: &gtk::Menu,
        label: &str,
        action: impl Fn(&Rc<Self>) + 'static,
    ) {
        let item = gtk::MenuItem::with_label(label);
        item.connect_activate(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| action(&this)
        ));
        menu.append(&item);
    }

    /// Clic derecho en la barra lateral, a la altura `y`.
    fn places_popup(self: &Rc<Self>, y: i32) {
        let menu = self.context_menu();
        let row = self.places.row_at_y(y);
        let pinned = row
            .as_ref()
            .and_then(|row| usize::try_from(row.index()).ok())
            .is_some_and(|index| self.place_rows.borrow()[index].pinned);
        if let Some(Location::Folder(folder)) = self.place_at(row.as_ref()).filter(|_| pinned) {
            menu.append(&self.pin_item("Mover a", &folder));
            self.menu_action(&menu, "Quitar de la barra", move |this| {
                this.change_places(|all| settings::pin(all, &folder, None));
            });
            menu.append(&gtk::SeparatorMenuItem::new());
        }
        if let Some((label, disk)) = row.as_ref().and_then(|row| self.disk_at(row)) {
            let action = match disk {
                Disk::Mount(_) | Disk::MountSystem(_) => "Montar",
                Disk::Eject(_) | Disk::EjectSystem(_) => "Expulsar",
            };
            self.menu_action(&menu, action, move |this| {
                this.use_disk(&label, disk.clone())
            });
            menu.append(&gtk::SeparatorMenuItem::new());
        }
        // Sobre un título no hay fila: es el de la primera que venga debajo.
        let section = (0..)
            .map_while(|index| self.places.row_at_index(index))
            .find(|row| row.allocation().y() + row.allocated_height() > y)
            .map(|row| row.widget_name().to_string());
        let sections = settings::sections(&settings::load());
        let index = sections
            .iter()
            .position(|known| Some(&known.name) == section.as_ref());
        if let Some(index) = index {
            let Section { name, folders } = sections[index].clone();
            let old = name.clone();
            self.menu_action(&menu, &format!("Renombrar «{name}»…"), move |this| {
                if let Some(new) = this.ask_section("Renombrar sección", &old) {
                    this.change_places(|all| {
                        for section in all.iter_mut().filter(|section| section.name == old) {
                            section.name.clone_from(&new);
                        }
                    });
                }
            });
            if index > 0 {
                self.menu_action(&menu, &format!("Quitar «{name}»"), move |this| {
                    if folders.is_empty() || this.confirm_section_removal(&name, folders.len()) {
                        this.change_places(|all| all.retain(|section| section.name != name));
                    }
                });
            }
        }
        self.menu_action(&menu, "Nueva sección…", |this| {
            if let Some(name) = this.ask_section("Nueva sección", "") {
                this.change_places(|all| {
                    all.push(Section {
                        name,
                        folders: Vec::new(),
                    });
                });
            }
        });
        menu.show_all();
        menu.popup_at_pointer(None);
    }

    fn confirm_section_removal(&self, name: &str, pins: usize) -> bool {
        let text = format!(
            "¿Quitar la sección «{name}»?\nSe desanclará lo que tiene ({}). Las carpetas no se borran.",
            count(pins, "carpeta")
        );
        let dialog = self.message_dialog(gtk::MessageType::Question, gtk::ButtonsType::None, &text);
        dialog.add_button("Cancelar", gtk::ResponseType::Cancel);
        dialog.add_button("Quitar", gtk::ResponseType::Ok);
        dialog.set_default_response(gtk::ResponseType::Cancel);
        run_dialog(&dialog) == gtk::ResponseType::Ok
    }

    fn mark_place(&self) {
        let index = self
            .place_rows
            .borrow()
            .iter()
            .position(|place| place.target.as_ref() == Some(&*self.location.borrow()));
        let row = index.and_then(|index| self.places.row_at_index(index as i32));
        self.places.select_row(row.as_ref());
    }

    // --- Listado ------------------------------------------------------------

    fn reload(self: &Rc<Self>) {
        self.sync(|| self.store.clear());
        self.entries.replace(Vec::new());
        self.path_entry.set_text(&self.path_text());
        let title = if self.in_trash() {
            "Papelera".into()
        } else {
            base_name(&self.folder())
        };
        self.window.set_title(&format!("AidyCExplorer — {title}"));
        self.update_pathbar();
        for (sort, column) in &self.columns {
            column.set_sort_indicator(*sort == self.sort.get());
            column.set_sort_order(if self.sort_desc.get() {
                gtk::SortType::Descending
            } else {
                gtk::SortType::Ascending
            });
        }
        self.update_free_space();

        let listed = if self.in_trash() {
            fs::list_trash()
        } else {
            fs::list_directory(&self.folder(), self.hidden_button.is_active())
        };
        let mut entries = match listed {
            Ok(entries) => entries,
            Err(error) => {
                self.sync_view_page();
                self.update_status();
                self.update_preview();
                self.mark_place();
                self.error(&format!("No se puede abrir:\n{error}"));
                return;
            }
        };
        let query = self.search.text().trim().to_lowercase();
        if !query.is_empty() {
            entries.retain(|entry| entry.name.to_lowercase().contains(&query));
        }
        let mut prefix = self.prefix.borrow().clone();
        // Lo recién creado o renombrado tiene que verse.
        if let Some(path) = self.pending_select.borrow().as_deref() {
            if !fs::starts_with(&base_name(path), &prefix) {
                prefix.clear();
                self.prefix.take();
            }
        }
        if !prefix.is_empty() {
            entries.retain(|entry| fs::starts_with(&entry.name, &prefix));
        }
        self.prefix_button
            .set_label(&format!("Empieza por «{prefix}»  ✕"));
        self.prefix_button.set_visible(!prefix.is_empty());
        self.sort_entries(&mut entries);
        for entry in &entries {
            self.store.insert_with_values(
                None,
                &[
                    (COL_ICON, &list_icon(icon_of(entry))),
                    (COL_NAME, &entry.name),
                    (COL_SIZE, &self.size_text(entry)),
                    (COL_MTIME, &fs::friendly_mtime(entry.mtime)),
                    (COL_KIND, &fs::kind_label(&entry.path, entry.is_dir)),
                ],
            );
        }
        self.entries.replace(entries);
        self.fill_thumbnails();
        self.sync_view_page();
        if let Some(path) = self.pending_select.take() {
            self.select_paths(&[path]);
        }
        self.update_status();
        self.update_preview();
        self.mark_place();
        self.save_settings();
    }

    fn sort_entries(&self, entries: &mut [DirEntry]) {
        let key = |entry: &DirEntry| {
            let name = entry.name.to_lowercase();
            match self.sort.get() {
                Sort::Name => (0, name),
                Sort::Size => (
                    self.known_size(entry).map_or(-1, |size| size as i64),
                    String::new(),
                ),
                Sort::Mtime => (entry.mtime, String::new()),
                Sort::Kind => (
                    0,
                    format!(
                        "{}\0{name}",
                        fs::kind_label(&entry.path, entry.is_dir).to_lowercase()
                    ),
                ),
            }
        };
        // Primero por nombre, para que los empates queden ordenados; las carpetas, delante.
        entries.sort_by_cached_key(|entry| entry.name.to_lowercase());
        if self.sort_desc.get() {
            entries.sort_by_cached_key(|entry| Reverse(key(entry)));
        } else {
            entries.sort_by_cached_key(key);
        }
        entries.sort_by_key(|entry| !entry.is_dir);
    }

    /// Las miniaturas solo se leen del disco cuando se ven: en la vista de iconos.
    fn fill_thumbnails(&self) {
        if self.view_mode.get() != ViewMode::Icons {
            return;
        }
        for (index, entry) in self.entries.borrow().iter().enumerate() {
            let Some(row) = self.store.iter(&row_path(index)) else {
                continue;
            };
            if self
                .store
                .value(&row, COL_PIXBUF as i32)
                .get::<Option<Pixbuf>>()
                .ok()
                .flatten()
                .is_none()
            {
                let image = if entry.is_dir {
                    None
                } else {
                    image_at(&entry.path, THUMB_SIZE)
                };
                let image = image.or_else(|| self.load_icon(icon_of(entry), ICON_VIEW_SIZE));
                self.store.set(&row, &[(COL_PIXBUF, &image)]);
            }
        }
    }

    /// La imagen de un icono, sea del tema o un archivo.
    fn load_icon(&self, icon: &str, size: i32) -> Option<Pixbuf> {
        if icon.starts_with('/') {
            image_at(Path::new(icon), size)
        } else {
            self.theme_icon(icon, size)
        }
    }

    /// Icono del tema; se guarda porque una carpeta repite los mismos pocos.
    fn theme_icon(&self, name: &str, size: i32) -> Option<Pixbuf> {
        let load = |name| {
            let theme = gtk::IconTheme::default()?;
            theme
                .load_icon(name, size, gtk::IconLookupFlags::USE_BUILTIN)
                .ok()
                .flatten()
        };
        let mut icons = self.icons.borrow_mut();
        icons
            .entry((name.to_owned(), size))
            .or_insert_with(|| load(name).or_else(|| load("text-x-generic")))
            .clone()
    }

    /// Muestra la lista o los iconos, o un mensaje cuando no hay nada que listar.
    fn sync_view_page(&self) {
        if !self.entries.borrow().is_empty() {
            self.view_stack
                .set_visible_child_name(match self.view_mode.get() {
                    ViewMode::List => "list",
                    ViewMode::Icons => "icons",
                });
            return;
        }
        let prefix = self.prefix.borrow();
        let no_match = format!("Nada empieza por «{prefix}»");
        let (icon_name, title, hint) = if !prefix.is_empty() {
            (
                "system-search-symbolic",
                no_match.as_str(),
                "Pulsa Esc para volver a ver todo.",
            )
        } else if !self.search.text().trim().is_empty() {
            (
                "system-search-symbolic",
                "Sin resultados",
                "Ningún archivo de esta carpeta coincide con la búsqueda.",
            )
        } else if self.in_trash() {
            (
                "user-trash-symbolic",
                "La papelera está vacía",
                "Lo que borres aparecerá aquí.",
            )
        } else {
            (
                "folder-symbolic",
                "Esta carpeta está vacía",
                "Arrastra archivos aquí o crea una carpeta nueva.",
            )
        };
        self.empty_icon
            .set_from_icon_name(Some(icon_name), gtk::IconSize::Dialog);
        self.empty_icon.set_pixel_size(72);
        self.empty_title.set_text(title);
        self.empty_hint.set_text(hint);
        self.view_stack.set_visible_child_name("empty");
    }

    fn set_view_mode(self: &Rc<Self>, mode: ViewMode) {
        let selected: Vec<PathBuf> = self
            .selected()
            .into_iter()
            .map(|entry| entry.path)
            .collect();
        self.view_mode.set(mode);
        self.fill_thumbnails();
        self.sync_view_page();
        self.sync(|| {
            self.list_mode_button.set_active(mode == ViewMode::List);
            self.icons_mode_button.set_active(mode == ViewMode::Icons);
        });
        if !selected.is_empty() {
            self.select_paths(&selected);
        }
        self.focus_view();
        self.save_settings();
    }

    fn focus_view(&self) {
        match self.view_mode.get() {
            ViewMode::List => self.list_view.grab_focus(),
            ViewMode::Icons => self.icon_view.grab_focus(),
        }
    }

    // --- Selección ----------------------------------------------------------

    fn selected(&self) -> Vec<DirEntry> {
        let mut rows: Vec<usize> = match self.view_mode.get() {
            ViewMode::List => self
                .list_view
                .selection()
                .selected_rows()
                .0
                .iter()
                .map(row_index)
                .collect(),
            ViewMode::Icons => self
                .icon_view
                .selected_items()
                .iter()
                .map(row_index)
                .collect(),
        };
        rows.sort_unstable();
        let entries = self.entries.borrow();
        rows.into_iter()
            .filter_map(|row| entries.get(row).cloned())
            .collect()
    }

    fn select_paths(&self, targets: &[PathBuf]) {
        let rows: Vec<gtk::TreePath> = self
            .entries
            .borrow()
            .iter()
            .enumerate()
            .filter(|(_, entry)| targets.contains(&entry.path))
            .map(|(index, _)| row_path(index))
            .collect();
        self.sync(|| match self.view_mode.get() {
            ViewMode::List => {
                let selection = self.list_view.selection();
                selection.unselect_all();
                rows.iter().for_each(|row| selection.select_path(row));
                if let Some(first) = rows.first() {
                    self.list_view.scroll_to_cell(
                        Some(first),
                        None::<&gtk::TreeViewColumn>,
                        true,
                        0.3,
                        0.0,
                    );
                }
            }
            ViewMode::Icons => {
                self.icon_view.unselect_all();
                rows.iter().for_each(|row| self.icon_view.select_path(row));
                if let Some(first) = rows.first() {
                    self.icon_view.scroll_to_path(first, true, 0.3, 0.0);
                }
            }
        });
        self.update_status();
        self.update_preview();
    }

    fn on_selection_changed(&self) {
        if !self.syncing.get() {
            self.update_status();
            self.update_preview();
        }
    }

    // --- Tamaño de carpetas -------------------------------------------------

    /// Bytes de un archivo, o de una carpeta si ya se midió.
    fn known_size(&self, entry: &DirEntry) -> Option<u64> {
        if entry.is_dir {
            self.sizer.get(&entry.path).map(|result| result.size)
        } else {
            Some(entry.size)
        }
    }

    fn size_text(&self, entry: &DirEntry) -> String {
        match self.known_size(entry) {
            Some(size) => human_size(size),
            None if self.sizer.is_pending(&entry.path) => "Calculando…".into(),
            None => "—".into(),
        }
    }

    fn update_row_size(&self, path: &Path) {
        let entries = self.entries.borrow();
        let Some(index) = entries.iter().position(|entry| entry.path == path) else {
            return;
        };
        if let Some(row) = self.store.iter(&row_path(index)) {
            self.store
                .set(&row, &[(COL_SIZE, &self.size_text(&entries[index]))]);
        }
    }

    fn folders(&self) -> Vec<PathBuf> {
        self.entries
            .borrow()
            .iter()
            .filter(|entry| entry.is_dir)
            .map(|entry| entry.path.clone())
            .collect()
    }

    fn measure(&self, folders: Vec<PathBuf>) {
        for path in self.sizer.queue_all(folders) {
            self.update_row_size(&path);
        }
    }

    fn measure_all_folders(self: &Rc<Self>) {
        if !self.in_trash() {
            self.measure(self.folders());
            self.update_sizes_button();
        }
    }

    fn on_folder_size(&self, path: &Path) {
        self.update_row_size(path);
        if self.selected().iter().any(|entry| entry.path == path) {
            self.update_status();
            self.update_preview();
        }
        self.update_sizes_button();
    }

    fn update_sizes_button(&self) {
        let mut missing = self.folders();
        missing.retain(|path| self.sizer.get(path).is_none());
        self.sizes_button
            .set_visible(!missing.is_empty() && !self.in_trash() && self.selected().is_empty());
        self.sizes_button
            .set_sensitive(!missing.iter().all(|path| self.sizer.is_pending(path)));
    }

    // --- Barra de estado y panel de detalles --------------------------------

    fn update_free_space(&self) {
        let usage = if self.in_trash() {
            None
        } else {
            gio::File::for_path(self.folder())
                .query_filesystem_info("filesystem::*", gio::Cancellable::NONE)
                .ok()
        };
        let read = |name| {
            usage
                .as_ref()
                .map_or(0, |usage| usage.attribute_uint64(name))
        };
        let (total, free, used) = (
            read("filesystem::size"),
            read("filesystem::free"),
            read("filesystem::used"),
        );
        self.free_label.set_visible(usage.is_some());
        self.free_bar
            .set_visible(usage.is_some() && !self.is_narrow());
        self.free_label.set_text(&format!(
            "{} libres de {}",
            human_size(free),
            human_size(total)
        ));
        self.free_bar.set_value(if total > 0 {
            used as f64 / total as f64
        } else {
            0.0
        });
    }

    fn update_status(&self) {
        let selected = self.selected();
        let total = count(self.entries.borrow().len(), "elemento");
        let text = match selected.as_slice() {
            [] => total,
            [DirEntry {
                origin: Some(origin),
                ..
            }] => format!("1 seleccionado · {}", origin.display()),
            _ => {
                let size: u64 = selected
                    .iter()
                    .filter_map(|entry| self.known_size(entry))
                    .sum();
                let unknown = selected
                    .iter()
                    .any(|entry| self.known_size(entry).is_none());
                let extra = match (size, unknown) {
                    (0, _) => String::new(),
                    (_, true) => format!(" ({} + carpetas)", human_size(size)),
                    _ => format!(" ({})", human_size(size)),
                };
                format!(
                    "{}{extra} de {total}",
                    count(selected.len(), "seleccionado")
                )
            }
        };
        self.status.set_text(&text);
    }

    /// Tamaño, contenido, modificado y ubicación; lo que llega como `None` se oculta.
    fn set_details(&self, values: [Option<String>; 4]) {
        for ((name, label), value) in self.preview_rows.iter().zip(values) {
            name.set_visible(value.is_some());
            label.set_visible(value.is_some());
            let value = value.filter(|value| !value.is_empty());
            label.set_text(value.as_deref().unwrap_or("—"));
            label.set_tooltip_text(value.as_deref());
        }
    }

    fn preview_icon(&self, name: &str) {
        match self.load_icon(name, PREVIEW_ICON) {
            Some(image) => self.preview_image.set_from_pixbuf(Some(&image)),
            None => self
                .preview_image
                .set_from_icon_name(Some(name), gtk::IconSize::Dialog),
        }
    }

    fn update_preview(&self) {
        let rows = self.selected();
        self.preview_actions.set_visible(rows.len() == 1);
        self.preview_meta.hide();
        self.sizes_button.hide();
        match rows.as_slice() {
            [] => self.preview_folder(),
            [entry] => self.preview_entry(entry),
            _ => self.preview_many(&rows),
        }
    }

    fn preview_folder(&self) {
        let contents = match self.entries.borrow().len() {
            0 => "Vacía".into(),
            total => count(total, "elemento"),
        };
        if self.in_trash() {
            self.preview_icon("user-trash");
            self.preview_kind.set_text("PAPELERA");
            self.preview_title.set_text("Papelera");
            self.set_details([None, Some(contents), None, None]);
            return;
        }
        let folder = self.folder();
        self.preview_icon(folder_icon_or_default(fs::folder_icon(&folder).as_deref()));
        self.preview_kind.set_text("CARPETA ACTUAL");
        self.preview_title.set_text(&base_name(&folder));
        let modified = folder
            .metadata()
            .map_or(0, |info| std::os::unix::fs::MetadataExt::mtime(&info));
        self.set_details([
            None,
            Some(contents),
            Some(fs::friendly_mtime(modified)),
            Some(folder.parent().unwrap_or(&folder).display().to_string()),
        ]);
        self.update_sizes_button();
    }

    fn preview_many(&self, rows: &[DirEntry]) {
        self.preview_icon("folder-documents");
        self.preview_kind.set_text("SELECCIÓN");
        self.preview_title
            .set_text(&format!("{} elementos seleccionados", rows.len()));
        let size: u64 = rows.iter().filter_map(|entry| self.known_size(entry)).sum();
        let waiting: Vec<PathBuf> = rows
            .iter()
            .filter(|entry| self.known_size(entry).is_none())
            .map(|entry| entry.path.clone())
            .collect();
        let total = match (waiting.is_empty() || self.in_trash(), size) {
            (true, _) => human_size(size),
            (false, 0) => "Calculando…".into(),
            _ => format!("Calculando… ({} hasta ahora)", human_size(size)),
        };
        if !self.in_trash() {
            self.measure(waiting);
        }
        let folders = rows.iter().filter(|entry| entry.is_dir).count();
        let parts: Vec<String> = [(folders, "carpeta"), (rows.len() - folders, "archivo")]
            .into_iter()
            .filter(|(number, _)| *number > 0)
            .map(|(number, noun)| count(number, noun))
            .collect();
        let place = (!self.in_trash()).then(|| self.folder().display().to_string());
        self.set_details([Some(total), Some(parts.join(" y ")), None, place]);
    }

    fn preview_entry(&self, entry: &DirEntry) {
        let trash = self.in_trash();
        let path = &entry.path;
        self.preview_title.set_text(&entry.name);
        self.preview_kind
            .set_text(&fs::kind_label(path, entry.is_dir).to_uppercase());
        self.preview_open_with.set_visible(!entry.is_dir);
        let place = match &entry.origin {
            Some(origin) => origin.display().to_string(),
            None => path.parent().unwrap_or(path).display().to_string(),
        };
        let modified = Some(fs::friendly_mtime(entry.mtime));
        if entry.is_dir {
            self.preview_icon(icon_of(entry));
            self.preview_open.set_label("Abrir carpeta");
            let size = match self.sizer.get(path) {
                Some(result) => Some(fs::describe_folder_size(&result)),
                None if trash => None,
                None => {
                    self.sizer.focus(Some(path));
                    self.update_row_size(path);
                    Some("Calculando…".into())
                }
            };
            self.set_details([size, Some(fs::folder_count(path)), modified, Some(place)]);
            return;
        }
        self.sizer.focus(None);
        self.set_details([Some(human_size(entry.size)), None, modified, Some(place)]);
        let plays_here = self.plays_here(entry);
        self.preview_open
            .set_label(if plays_here { "Reproducir" } else { "Abrir" });
        match image_at(path, PREVIEW_MAX) {
            Some(image) => self.preview_image.set_from_pixbuf(Some(&image)),
            None => self.preview_icon(fs::icon_name(entry)),
        }
        self.preview_meta.set_visible(plays_here);
    }

    fn is_playable(&self, entry: &DirEntry) -> bool {
        !entry.is_dir && !self.in_trash() && fs::media_kind(&entry.path).is_some()
    }

    /// Se abre en el reproductor integrado, salvo que se eligiera otra app para el tipo.
    fn plays_here(&self, entry: &DirEntry) -> bool {
        self.is_playable(entry) && !settings::opens_outside(&fs::content_type(&entry.path))
    }

    // --- Abrir --------------------------------------------------------------

    fn activate(self: &Rc<Self>, row: &gtk::TreePath) {
        let entry = self.entries.borrow().get(row_index(row)).cloned();
        if let Some(entry) = entry {
            self.open(&entry);
        }
    }

    fn open_selected(self: &Rc<Self>) {
        if let Some(entry) = self.selected().first() {
            self.open(entry);
        }
    }

    fn open(self: &Rc<Self>, entry: &DirEntry) {
        if entry.is_dir {
            self.navigate(Location::Folder(entry.path.clone()), None);
            return;
        }
        if self.plays_here(entry) && player::play(&entry.path, self.hidden_button.is_active()) {
            return;
        }
        if self.is_archive(entry) && !settings::opens_outside(&fs::content_type(&entry.path)) {
            self.ask_archive(entry);
            return;
        }
        let uri = fs::uri_of(&entry.path);
        if let Err(error) = gio::AppInfo::launch_default_for_uri(&uri, gio::AppLaunchContext::NONE)
        {
            self.error(&format!("No se pudo abrir {}:\n{error}", entry.name));
        }
    }

    // --- Extraer comprimidos -------------------------------------------------

    fn is_archive(&self, entry: &DirEntry) -> bool {
        !entry.is_dir && !self.in_trash() && archives::is_archive(&entry.path)
    }

    fn ask_archive(self: &Rc<Self>, entry: &DirEntry) {
        let text = format!(
            "¿Extraer «{}»?\nSe extraerá en esta misma carpeta, sin reemplazar nada.",
            entry.name
        );
        let dialog = self.message_dialog(gtk::MessageType::Question, gtk::ButtonsType::None, &text);
        dialog.add_button("Cancelar", gtk::ResponseType::Cancel);
        dialog.add_button("Abrir con…", gtk::ResponseType::No);
        dialog
            .add_button("Extraer aquí", gtk::ResponseType::Ok)
            .style_context()
            .add_class("suggested-action");
        dialog.set_default_response(gtk::ResponseType::Ok);
        match run_dialog(&dialog) {
            gtk::ResponseType::Ok => {
                self.queue_extractions(vec![entry.path.clone()], self.folder());
            }
            gtk::ResponseType::No => self.open_with_selected(),
            _ => {}
        }
    }

    fn extract_here(self: &Rc<Self>) {
        self.queue_extractions(self.selected_paths(), self.folder());
    }

    fn extract_to(self: &Rc<Self>) {
        let paths = self.selected_paths();
        let dialog = gtk::FileChooserDialog::with_buttons(
            Some("Extraer en…"),
            Some(&self.window),
            gtk::FileChooserAction::SelectFolder,
            &[
                ("Cancelar", gtk::ResponseType::Cancel),
                ("Extraer", gtk::ResponseType::Ok),
            ],
        );
        style_dialog(&dialog);
        dialog.set_current_folder(self.folder());
        let (response, dest) = run_form(&dialog, || dialog.filename());
        if let Some(dest) = dest.filter(|_| response == gtk::ResponseType::Ok) {
            self.queue_extractions(paths, dest);
        }
    }

    /// Se extrae de uno en uno; los demás esperan.
    fn queue_extractions(self: &Rc<Self>, paths: Vec<PathBuf>, dest: PathBuf) {
        self.extract_queue
            .borrow_mut()
            .extend(paths.into_iter().map(|path| (path, dest.clone(), None)));
        if self.extraction.borrow().is_none() {
            self.next_extraction();
        } else {
            self.update_extract_box();
        }
    }

    fn next_extraction(&self) {
        let next = self.extract_queue.borrow_mut().pop_front();
        let job = next.map(|(archive, dest, password)| {
            let cancel = Arc::new(AtomicBool::new(false));
            let (path, target, cancelled) = (archive.clone(), dest.clone(), cancel.clone());
            let thread = std::thread::spawn(move || {
                let result = archives::extract(&path, &target, password.as_deref(), &cancelled);
                glib::idle_add_once(move || {
                    if let Some(explorer) = EXPLORER.with_borrow(Weak::upgrade) {
                        explorer.on_extracted(result);
                    }
                });
            });
            Extraction {
                archive,
                dest,
                cancel,
                thread,
            }
        });
        self.extraction.replace(job);
        self.update_extract_box();
    }

    fn update_extract_box(&self) {
        let job = self.extraction.borrow();
        self.extract_box.set_visible(job.is_some());
        let Some(job) = job.as_ref() else {
            self.extract_spinner.stop();
            return;
        };
        let waiting = match self.extract_queue.borrow().len() {
            0 => String::new(),
            more => format!(" (faltan {more})"),
        };
        self.extract_label
            .set_text(&format!("Extrayendo {}…{waiting}", base_name(&job.archive)));
        self.extract_spinner.start();
    }

    fn cancel_extractions(self: &Rc<Self>) {
        self.extract_queue.borrow_mut().clear();
        if let Some(job) = self.extraction.borrow().as_ref() {
            job.cancel.store(true, Ordering::Relaxed);
            self.extract_label.set_text("Cancelando…");
        }
    }

    /// Al cerrar: espera a que se borre lo que quedó a medias.
    fn stop_extractions(&self) {
        self.extract_queue.borrow_mut().clear();
        if let Some(job) = self.extraction.take() {
            job.cancel.store(true, Ordering::Relaxed);
            let _ = job.thread.join();
        }
    }

    fn on_extracted(self: &Rc<Self>, result: Result<PathBuf, archives::Error>) {
        let job = self.extraction.borrow();
        let Some((archive, dest)) = job
            .as_ref()
            .map(|job| (job.archive.clone(), job.dest.clone()))
        else {
            return; // la ventana se cerró
        };
        drop(job);
        let name = base_name(&archive);
        match result {
            Ok(path) => {
                if !self.in_trash() && self.folder() == dest {
                    self.pending_select.replace(Some(path.clone()));
                    self.files_changed();
                }
                self.status
                    .set_text(&format!("Extraído: {}", base_name(&path)));
            }
            Err(archives::Error::Cancelled) => self.status.set_text("Extracción cancelada"),
            Err(archives::Error::PasswordNeeded { wrong }) => {
                let mut label = format!("Contraseña de «{name}»");
                if wrong {
                    label = format!("La contraseña no es correcta. {label}");
                }
                let password = self.prompt("Archivo con contraseña", &label, "", true);
                if let Some(password) = password.filter(|password| !password.is_empty()) {
                    self.extract_queue
                        .borrow_mut()
                        .push_front((archive, dest, Some(password)));
                }
            }
            Err(archives::Error::Failed(error)) => self.error(&format!("{name}\n\n{error}")),
        }
        // Hasta aquí sigue puesta: lo que se pida con un diálogo abierto espera su turno.
        self.next_extraction();
    }

    fn open_terminal(self: &Rc<Self>) {
        let selected = self.selected();
        let [entry] = selected.as_slice() else { return };
        let preferred = std::env::var_os("TERMINAL").filter(|name| !name.is_empty());
        let Some(terminal) = preferred
            .iter()
            .map(OsString::as_os_str)
            .chain(TERMINALS.map(OsStr::new))
            .find_map(glib::find_program_in_path)
        else {
            self.error("No se encontró ninguna terminal instalada");
            return;
        };
        let launcher = gio::SubprocessLauncher::new(gio::SubprocessFlags::NONE);
        launcher.set_cwd(&entry.path);
        if let Err(error) = launcher.spawn(&[terminal.as_os_str()]) {
            self.error(&format!("No se pudo abrir la terminal:\n{error}"));
        }
    }

    fn set_wallpaper(self: &Rc<Self>) {
        let selected = self.selected();
        let [entry] = selected.as_slice() else { return };
        let path = entry.path.clone();
        self.status.set_text("Cambiando el fondo de pantalla…");
        glib::spawn_future_local(clone!(
            #[weak(rename_to = this)]
            self,
            async move {
                let result = gio::spawn_blocking(move || wallpaper::set(&path)).await;
                match result.unwrap_or_else(|_| Err("Error inesperado".into())) {
                    Ok(wallpaper::Lasts::Always) => {
                        this.status.set_text("Fondo de pantalla cambiado");
                    }
                    Ok(wallpaper::Lasts::Session) => this
                        .status
                        .set_text("Fondo de pantalla cambiado hasta que cierres la sesión"),
                    Err(error) => {
                        this.update_status();
                        this.error(&format!(
                            "No se pudo cambiar el fondo de pantalla:\n{error}"
                        ));
                    }
                }
            }
        ));
    }

    fn open_with_selected(self: &Rc<Self>) {
        let selected = self.selected();
        let [entry] = selected.as_slice() else { return };
        if entry.is_dir {
            return;
        }
        let content = fs::content_type(&entry.path);
        let (apps, mut suggested) = apps_for(&content);
        // `None` es lo que hace el propio explorador: reproducir o extraer.
        let mut apps: Vec<Option<gio::AppInfo>> = apps.into_iter().map(Some).collect();
        let archive = self.is_archive(entry);
        let ours = archive || self.is_playable(entry);
        if ours {
            apps.insert(0, None);
            suggested += 1;
        }
        let current = if ours && !settings::opens_outside(&content) {
            Some(0)
        } else {
            gio::AppInfo::default_for_type(&content, false).and_then(|default| {
                apps.iter()
                    .position(|app| app.as_ref().is_some_and(|app| app.equal(&default)))
            })
        };

        let dialog = self.form_dialog("Abrir con…", "Abrir");
        dialog.set_default_size(420, 460);
        let area = dialog.content_area();
        area.set_border_width(12);
        area.set_spacing(8);
        let label = gtk::Label::new(Some(&format!("Abrir «{}» con:", entry.name)));
        label.set_xalign(0.0);
        label.set_ellipsize(pango::EllipsizeMode::Middle);
        area.pack_start(&label, false, false, 0);
        let search = gtk::SearchEntry::new();
        search.set_placeholder_text(Some("Buscar un programa"));
        search.set_activates_default(true);
        area.pack_start(&search, false, false, 0);

        let own_name = if archive {
            "Extraer con AidyCExplorer"
        } else {
            "Reproductor de AidyCExplorer"
        };
        let list = gtk::ListBox::new();
        list.set_activate_on_single_click(false);
        let mut names = Vec::new();
        for app in &apps {
            let name = app.as_ref().map_or_else(|| own_name.into(), app_label);
            let image = match app.as_ref().and_then(|app| app.icon()) {
                Some(icon) => gtk::Image::from_gicon(&icon, gtk::IconSize::LargeToolbar),
                None if app.is_none() => gtk::Image::from_pixbuf(logo_pixbuf(LIST_ICON).as_ref()),
                None => icon("application-x-executable", gtk::IconSize::LargeToolbar),
            };
            image.set_pixel_size(LIST_ICON);
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            content.pack_start(&image, false, false, 0);
            content.pack_start(&left_label(&name, "app-name"), true, true, 0);
            list.add(&content);
            names.push(name.to_lowercase());
        }
        list.set_header_func(Some(Box::new(move |row, before| {
            let group = |row: &gtk::ListBoxRow| (row.index() as usize) < suggested;
            if before.is_some_and(|before| group(before) == group(row)) {
                row.set_header(gtk::Widget::NONE);
                return;
            }
            let title = if group(row) {
                "RECOMENDADOS"
            } else {
                "TODOS LOS DEMÁS"
            };
            let header = left_label(title, "places-header");
            header.show();
            row.set_header(Some(&header));
        })));
        let matches = clone!(
            #[weak]
            search,
            #[upgrade_or]
            true,
            move |row: &gtk::ListBoxRow| {
                names[row.index() as usize].contains(search.text().trim().to_lowercase().as_str())
            }
        );
        let matches = Rc::new(matches);
        list.set_filter_func(Some(Box::new({
            let matches = matches.clone();
            move |row| matches(row)
        })));
        search.connect_changed(clone!(
            #[weak]
            list,
            move |_| {
                list.invalidate_filter();
                let first = (0..)
                    .map_while(|index| list.row_at_index(index))
                    .find(|row| matches(row));
                list.select_row(first.as_ref());
            }
        ));
        list.connect_row_activated(clone!(
            #[weak]
            dialog,
            move |_, _| dialog.response(gtk::ResponseType::Ok)
        ));
        list.select_row(list.row_at_index(current.unwrap_or(0) as i32).as_ref());
        let scroll = scrolled(&list, gtk::PolicyType::Never);
        area.pack_start(&scroll, true, true, 0);
        let remember = gtk::CheckButton::with_label("Usar siempre para este tipo de archivo");
        area.pack_start(&remember, false, false, 0);
        dialog.show_all();

        let (response, (chosen, always)) = run_form(&dialog, || {
            (
                list.selected_row().map(|row| row.index() as usize),
                remember.is_active(),
            )
        });
        let Some(app) = chosen
            .filter(|_| response == gtk::ResponseType::Ok)
            .map(|index| &apps[index])
        else {
            return;
        };
        if always {
            let saved = match app {
                Some(app) => app
                    .set_as_default_for_type(&content)
                    .map_err(|error| error.to_string()),
                None => Ok(()),
            }
            .and_then(|()| {
                if ours {
                    settings::set_opens_outside(&content, app.is_some())
                } else {
                    Ok(())
                }
            });
            if let Err(error) = saved {
                self.error(&error);
            }
            self.update_preview();
        }
        let Some(app) = app else {
            if archive {
                self.queue_extractions(vec![entry.path.clone()], self.folder());
                return;
            }
            player::play(&entry.path, self.hidden_button.is_active());
            return;
        };
        if let Err(error) =
            app.launch_uris(&[&fs::uri_of(&entry.path)], gio::AppLaunchContext::NONE)
        {
            self.error(&error.to_string());
        }
    }

    // --- Copiar, pegar, renombrar, borrar -----------------------------------

    fn copy(self: &Rc<Self>) {
        self.take_to_clipboard(false);
    }

    fn cut(self: &Rc<Self>) {
        self.take_to_clipboard(true);
    }

    fn take_to_clipboard(&self, cut: bool) {
        let paths: Vec<PathBuf> = self
            .selected()
            .into_iter()
            .map(|entry| entry.path)
            .collect();
        if paths.is_empty() {
            return;
        }
        // También para las demás apps: cada una pide el formato que entiende.
        let uris: Vec<String> = paths
            .iter()
            .map(|path| fs::uri_of(&path.canonicalize().unwrap_or(path.clone())))
            .collect();
        self.clipboard.replace((paths, cut));
        const URIS: u32 = 0;
        const GNOME: u32 = 1;
        const TEXT: u32 = 2;
        let targets = [
            ("text/uri-list", URIS),
            ("x-special/gnome-copied-files", GNOME),
            ("text/plain", TEXT),
            ("text/plain;charset=utf-8", TEXT),
            ("UTF8_STRING", TEXT),
        ]
        .map(|(name, info)| gtk::TargetEntry::new(name, gtk::TargetFlags::empty(), info));
        let total = uris.len();
        let owned = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_with_data(
            &targets,
            move |_, data, info| {
                let text = uris.join("\n");
                match info {
                    URIS => {
                        data.set_uris(&uris.iter().map(String::as_str).collect::<Vec<_>>());
                    }
                    GNOME => {
                        let verb = if cut { "cut" } else { "copy" };
                        data.set(&data.target(), 8, format!("{verb}\n{text}").as_bytes());
                    }
                    _ => {
                        data.set_text(&text);
                    }
                }
            },
        );
        self.status.set_text(&if owned {
            format!(
                "{} al portapapeles",
                count(total, if cut { "cortado" } else { "copiado" })
            )
        } else {
            "No se pudo usar el portapapeles del sistema".into()
        });
    }

    /// La ruta como texto; si hay varias, una por línea.
    fn copy_path(self: &Rc<Self>) {
        let paths = self.selected_paths();
        let text: Vec<String> = paths
            .iter()
            .map(|path| path.display().to_string())
            .collect();
        gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(&text.join("\n"));
        // Sustituye a los archivos copiados o cortados: «Pegar» ya no debe traerlos.
        self.clipboard.take();
        self.status.set_text(if paths.len() == 1 {
            "Ruta copiada al portapapeles"
        } else {
            "Rutas copiadas al portapapeles"
        });
    }

    fn paste(self: &Rc<Self>) {
        if self.in_trash() {
            self.error("No se puede pegar en la papelera");
            return;
        }
        let (paths, cut) = self.clipboard.borrow().clone();
        if paths.is_empty() {
            return;
        }
        if cut {
            self.clipboard.take();
        }
        let folder = self.folder();
        let operation = if cut { fs::move_entry } else { fs::copy_entry };
        self.for_each(&paths, |path| operation(path, &folder));
    }

    /// Aplica la operación a cada archivo, recarga y muestra juntos los errores.
    fn for_each(
        self: &Rc<Self>,
        paths: &[PathBuf],
        operation: impl Fn(&Path) -> std::io::Result<()>,
    ) -> usize {
        let errors: Vec<String> = paths
            .iter()
            .filter_map(|path| Some(format!("{}: {}", base_name(path), operation(path).err()?)))
            .collect();
        self.files_changed();
        if !errors.is_empty() {
            self.error(&errors.join("\n"));
        }
        paths.len() - errors.len()
    }

    fn selected_paths(&self) -> Vec<PathBuf> {
        self.selected()
            .into_iter()
            .map(|entry| entry.path)
            .collect()
    }

    fn rename(self: &Rc<Self>) {
        let selected = self.selected();
        let [entry] = selected.as_slice() else { return };
        if self.in_trash() {
            return;
        }
        let Some(name) = self.prompt("Renombrar", "Nombre nuevo", &entry.name, false) else {
            return;
        };
        if name != entry.name {
            self.finish_naming(fs::rename_entry(&entry.path, &name));
        }
    }

    fn new_folder(self: &Rc<Self>) {
        if self.in_trash() {
            self.error("No se pueden crear carpetas en la papelera");
            return;
        }
        if let Some(name) = self.prompt(
            "Nueva carpeta",
            "Nombre de la carpeta",
            "Carpeta nueva",
            false,
        ) {
            self.finish_naming(fs::make_directory(&self.folder(), &name));
        }
    }

    fn finish_naming(self: &Rc<Self>, result: std::io::Result<PathBuf>) {
        match result {
            Ok(path) => {
                self.pending_select.replace(Some(path));
                self.files_changed();
            }
            Err(error) => self.error(&error.to_string()),
        }
    }

    fn trash_selected(self: &Rc<Self>) {
        let paths = self.selected_paths();
        if !paths.is_empty() && !self.in_trash() {
            self.for_each(&paths, fs::move_to_trash);
        }
    }

    fn restore_selected(self: &Rc<Self>) {
        self.for_each(&self.selected_paths(), |path| {
            fs::restore_trash(path).map(drop)
        });
    }

    fn delete_selected(self: &Rc<Self>) {
        let rows = self.selected();
        if rows.is_empty() {
            return;
        }
        let names: Vec<&str> = rows
            .iter()
            .take(6)
            .map(|entry| entry.name.as_str())
            .collect();
        let more = if rows.len() > 6 { "…" } else { "" };
        let dialog = self.message_dialog(
            gtk::MessageType::Warning,
            gtk::ButtonsType::None,
            &format!("¿Eliminar {} para siempre?", count(rows.len(), "elemento")),
        );
        dialog.set_secondary_text(Some(&format!(
            "{}{more}\n\nNo se podrá recuperar desde la papelera.",
            names.join(", ")
        )));
        dialog.add_button("Cancelar", gtk::ResponseType::Cancel);
        dialog
            .add_button("Eliminar", gtk::ResponseType::Ok)
            .style_context()
            .add_class("destructive-action");
        dialog.set_default_response(gtk::ResponseType::Cancel);
        if run_dialog(&dialog) == gtk::ResponseType::Ok {
            let paths: Vec<PathBuf> = rows.into_iter().map(|entry| entry.path).collect();
            let operation = if self.in_trash() {
                fs::delete_trash_item
            } else {
                fs::delete_path
            };
            self.for_each(&paths, operation);
        }
    }

    fn properties(self: &Rc<Self>) {
        let selected = self.selected();
        let [entry] = selected.as_slice() else { return };
        let kind = if entry.is_dir {
            "Carpeta".into()
        } else {
            fs::content_type(&entry.path)
        };
        let size = if entry.is_dir {
            "—".into()
        } else {
            human_size(entry.size)
        };
        let origin = entry.origin.as_ref().map_or_else(String::new, |origin| {
            format!("\nOrigen: {}", origin.display())
        });
        let text = format!(
            "{}\nTipo: {kind}\nTamaño: {size}\nRuta: {}{origin}",
            entry.name,
            entry.path.display()
        );
        let dialog = self.message_dialog(gtk::MessageType::Info, gtk::ButtonsType::None, &text);
        if entry.is_dir && !self.in_trash() {
            dialog.add_button("Cambiar icono…", gtk::ResponseType::Apply);
        }
        dialog.add_button("Cerrar", gtk::ResponseType::Close);
        dialog.set_default_response(gtk::ResponseType::Close);
        if run_dialog(&dialog) == gtk::ResponseType::Apply {
            self.change_folder_icon(entry);
        }
    }

    // --- Icono de una carpeta -----------------------------------------------

    fn change_folder_icon(self: &Rc<Self>, entry: &DirEntry) {
        const IMAGE: gtk::ResponseType = gtk::ResponseType::Other(1);
        const RESET: gtk::ResponseType = gtk::ResponseType::Other(2);
        // Solo carpetas que el tema tenga en grande: las demás se verían diminutas.
        let mut icons: Vec<(String, Pixbuf)> = gtk::IconTheme::default()
            .map_or_else(Vec::new, |theme| theme.list_icons(Some("Places")))
            .into_iter()
            .filter(|name| name.starts_with("folder") && !name.ends_with("-symbolic"))
            .filter_map(|name| Some((name.to_string(), self.theme_icon(&name, ICON_VIEW_SIZE)?)))
            .filter(|(_, image)| image.width() >= ICON_VIEW_SIZE / 2)
            .collect();
        icons.sort_by(|a, b| a.0.cmp(&b.0));

        let dialog = self.form_dialog("Icono de la carpeta", "Aceptar");
        dialog.set_default_size(620, 460);
        let mut extra = vec![dialog.add_button("Elegir una imagen…", IMAGE)];
        if entry.icon.is_some() {
            extra.push(dialog.add_button("Quitar icono", RESET));
        }
        for button in extra {
            if let Some(buttons) = button.parent().and_downcast::<gtk::ButtonBox>() {
                buttons.set_child_secondary(&button, true);
            }
        }
        let area = dialog.content_area();
        area.set_border_width(12);
        area.set_spacing(8);
        let label = gtk::Label::new(Some(&format!("Icono para «{}»:", entry.name)));
        label.set_xalign(0.0);
        area.pack_start(&label, false, false, 0);

        let store = gtk::ListStore::new(&[Pixbuf::static_type(), glib::Type::STRING]);
        for (name, image) in &icons {
            let label = name.trim_start_matches("folder").trim_matches(['-', '_']);
            let label = if label.is_empty() { "normal" } else { label };
            store.insert_with_values(None, &[(0, image), (1, &label)]);
        }
        let grid = gtk::IconView::with_model(&store);
        grid.set_pixbuf_column(0);
        grid.set_text_column(1);
        grid.set_item_width(84);
        fill_width(&grid);
        grid.set_selection_mode(gtk::SelectionMode::Browse);
        grid.connect_item_activated(clone!(
            #[weak]
            dialog,
            move |_, _| dialog.response(gtk::ResponseType::Ok)
        ));
        let current = entry.icon.as_deref().unwrap_or("folder");
        if let Some(index) = icons.iter().position(|(name, _)| name == current) {
            grid.select_path(&row_path(index));
            grid.scroll_to_path(&row_path(index), true, 0.5, 0.0);
        }
        area.pack_start(&scrolled(&grid, gtk::PolicyType::Never), true, true, 0);
        dialog.show_all();

        let (response, chosen) = run_form(&dialog, || grid.selected_items().first().map(row_index));
        let icon = match response {
            gtk::ResponseType::Ok => match chosen {
                Some(index) => Some(icons[index].0.clone()).filter(|name| name != "folder"),
                None => return,
            },
            IMAGE => match self.choose_image() {
                Some(path) => Some(path),
                None => return,
            },
            RESET => None,
            _ => return,
        };
        self.finish_naming(
            fs::set_folder_icon(&entry.path, icon.as_deref()).map(|()| entry.path.clone()),
        );
    }

    fn choose_image(&self) -> Option<String> {
        let dialog = gtk::FileChooserDialog::with_buttons(
            Some("Elegir una imagen"),
            Some(&self.window),
            gtk::FileChooserAction::Open,
            &[
                ("Cancelar", gtk::ResponseType::Cancel),
                ("Elegir", gtk::ResponseType::Ok),
            ],
        );
        style_dialog(&dialog);
        dialog.set_current_folder(
            glib::user_special_dir(glib::UserDirectory::Pictures).unwrap_or_else(glib::home_dir),
        );
        let filter = gtk::FileFilter::new();
        filter.set_name(Some("Imágenes"));
        filter.add_pixbuf_formats();
        dialog.add_filter(filter);
        let (response, path) = run_form(&dialog, || dialog.filename());
        let path = path.filter(|_| response == gtk::ResponseType::Ok)?;
        if image_at(&path, LIST_ICON).is_none() {
            self.error("Esa imagen no se puede usar como icono");
            return None;
        }
        match path.to_str() {
            Some(path) => Some(path.into()),
            None => {
                self.error("El nombre de esa imagen no es válido");
                None
            }
        }
    }

    // --- Arrastrar y soltar -------------------------------------------------

    fn connect_drops(self: &Rc<Self>) {
        accept_files(&self.list_view, gtk::DestDefaults::empty());
        accept_files(&self.icon_view, gtk::DestDefaults::empty());
        accept_files(&self.places, gtk::DestDefaults::empty());

        for view in [
            self.list_view.upcast_ref::<gtk::Widget>(),
            self.icon_view.upcast_ref(),
        ] {
            view.connect_drag_begin(clone!(
                #[weak(rename_to = this)]
                self,
                move |_, context| {
                    this.press_path.take();
                    let selected = this.selected();
                    let icon = match selected.as_slice() {
                        [entry] => fs::icon_name(entry),
                        _ => "edit-copy",
                    };
                    context.drag_set_icon_name(icon, 0, 0);
                }
            ));
            view.connect_drag_data_get(clone!(
                #[weak(rename_to = this)]
                self,
                move |view, _, data, _, _| {
                    let uris: Vec<String> = this
                        .selected_paths()
                        .iter()
                        .map(|path| fs::uri_of(path))
                        .collect();
                    data.set_uris(&uris.iter().map(String::as_str).collect::<Vec<_>>());
                    view.stop_signal_emission_by_name("drag-data-get");
                }
            ));
            view.connect_drag_end(clone!(
                #[weak(rename_to = this)]
                self,
                move |_, context| {
                    if context.selected_action() == DragAction::MOVE {
                        this.files_changed();
                    }
                }
            ));
        }

        self.list_view.connect_drag_motion(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            false,
            move |view, context, x, y, time| {
                let mut row = this.folder_row_at(x, y);
                let mut action = NO_ACTION;
                if !this.in_trash() {
                    let internal = context
                        .drag_get_source_widget()
                        .is_some_and(|source| source == *view);
                    if internal
                        && row
                            .as_ref()
                            .is_none_or(|row| view.selection().path_is_selected(row))
                    {
                        row = None;
                    } else {
                        action = this.drop_action(context, false);
                    }
                }
                let position = match row {
                    Some(_) => gtk::TreeViewDropPosition::IntoOrAfter,
                    None => gtk::TreeViewDropPosition::Before,
                };
                view.set_drag_dest_row(row.as_ref(), position);
                context.drag_status(action, time);
                true
            }
        ));
        self.icon_view.connect_drag_motion(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            false,
            move |_, context, _, _, time| {
                let action = if this.in_trash() {
                    NO_ACTION
                } else {
                    this.drop_action(context, false)
                };
                context.drag_status(action, time);
                true
            }
        ));
        self.places.connect_drag_motion(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            false,
            move |places, context, _, y, time| {
                let row = places.row_at_y(y);
                let action = match this.place_at(row.as_ref()) {
                    Some(target) => this.drop_action(context, target == Location::Trash),
                    None => NO_ACTION,
                };
                match row.filter(|_| action != NO_ACTION) {
                    Some(row) => places.drag_highlight_row(&row),
                    None => places.drag_unhighlight_row(),
                }
                context.drag_status(action, time);
                true
            }
        ));
        self.places
            .connect_drag_leave(|places, _, _| places.drag_unhighlight_row());

        self.list_view.connect_drag_drop(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            false,
            move |view, context, x, y, time| {
                let row = this.folder_row_at(x, y);
                this.request_drop(view.upcast_ref(), context, this.drop_target(row), time)
            }
        ));
        self.icon_view.connect_drag_drop(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            false,
            move |view, context, x, y, time| {
                let row = view
                    .dest_item_at_pos(x, y)
                    .map(|(row, _)| row)
                    .filter(|row| this.is_folder_row(row));
                this.request_drop(view.upcast_ref(), context, this.drop_target(row), time)
            }
        ));
        self.places.connect_drag_drop(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            false,
            move |places, context, _, y, time| {
                places.drag_unhighlight_row();
                let target = this.place_at(places.row_at_y(y).as_ref());
                this.request_drop(places.upcast_ref(), context, target, time)
            }
        ));
        for widget in [
            self.list_view.upcast_ref::<gtk::Widget>(),
            self.icon_view.upcast_ref(),
            self.places.upcast_ref(),
        ] {
            widget.connect_drag_data_received(clone!(
                #[weak(rename_to = this)]
                self,
                move |widget, context, _, _, data, _, time| {
                    widget.stop_signal_emission_by_name("drag-data-received");
                    let paths = fs::paths_from_uris(&data.uris());
                    let target = this.drop_dest.take();
                    context.drag_finish(!paths.is_empty() && target.is_some(), false, time);
                    if let Some(target) = target {
                        this.transfer_later(
                            paths,
                            target,
                            context.selected_action() == DragAction::MOVE,
                        );
                    }
                }
            ));
        }
    }

    fn is_folder_row(&self, row: &gtk::TreePath) -> bool {
        self.entries
            .borrow()
            .get(row_index(row))
            .is_some_and(|entry| entry.is_dir)
    }

    fn folder_row_at(&self, x: i32, y: i32) -> Option<gtk::TreePath> {
        let (row, _) = self.list_view.dest_row_at_pos(x, y)?;
        row.filter(|row| self.is_folder_row(row))
    }

    /// La carpeta bajo el puntero o, si no hay, la que se está viendo.
    fn drop_target(&self, row: Option<gtk::TreePath>) -> Option<Location> {
        if self.in_trash() {
            return None;
        }
        let entries = self.entries.borrow();
        let folder = row.and_then(|row| {
            entries
                .get(row_index(&row))
                .map(|entry| Location::Folder(entry.path.clone()))
        });
        Some(folder.unwrap_or_else(|| self.location()))
    }

    fn drop_action(&self, context: &gdk::DragContext, move_only: bool) -> DragAction {
        let offered = context.actions();
        if move_only {
            return offered & DragAction::MOVE;
        }
        let wanted = if context.drag_get_source_widget().is_some() {
            if self.ctrl_held(context) {
                DragAction::COPY
            } else {
                DragAction::MOVE
            }
        } else {
            context.suggested_action()
        };
        [wanted, DragAction::COPY, DragAction::MOVE]
            .into_iter()
            .find(|action| offered.intersects(*action))
            .unwrap_or(NO_ACTION)
    }

    fn ctrl_held(&self, context: &gdk::DragContext) -> bool {
        self.window.window().is_some_and(|window| {
            window
                .device_position(&context.device())
                .3
                .contains(ModifierType::CONTROL_MASK)
        })
    }

    fn request_drop(
        &self,
        widget: &gtk::Widget,
        context: &gdk::DragContext,
        target: Option<Location>,
        time: u32,
    ) -> bool {
        match widget
            .drag_dest_find_target(context, None)
            .filter(|_| target.is_some())
        {
            Some(format) => {
                self.drop_dest.replace(target);
                widget.drag_get_data(context, &format, time);
            }
            None => context.drag_finish(false, false, time),
        }
        true
    }

    /// Mueve o copia lo soltado cuando el arrastre ya terminó.
    fn transfer_later(self: &Rc<Self>, paths: Vec<PathBuf>, target: Location, moved: bool) {
        if paths.is_empty() {
            return;
        }
        glib::idle_add_local_once(clone!(
            #[weak(rename_to = this)]
            self,
            move || {
                let (done, summary) = match target {
                    Location::Trash => (
                        this.for_each(&paths, fs::move_to_trash),
                        "enviado(s) a la papelera".into(),
                    ),
                    Location::Folder(folder) => {
                        let operation = if moved {
                            fs::move_entry
                        } else {
                            fs::copy_entry
                        };
                        let sources = fs::drop_sources(paths, &folder);
                        let verb = if moved { "movido(s)" } else { "copiado(s)" };
                        let done = this.for_each(&sources, |path| operation(path, &folder));
                        (done, format!("{verb} a {}", base_name(&folder)))
                    }
                };
                if done > 0 {
                    this.status.set_text(&format!("{done} {summary}"));
                }
            }
        ));
    }

    // --- Ratón, menú y teclado ----------------------------------------------

    fn on_list_button_press(self: &Rc<Self>, event: &gdk::EventButton) -> Propagation {
        self.press_path.take();
        let (x, y) = event.position();
        let selection = self.list_view.selection();
        let row = self
            .list_view
            .path_at_pos(x as i32, y as i32)
            .and_then(|(row, ..)| row);
        let was_selected = row
            .as_ref()
            .is_some_and(|row| selection.path_is_selected(row));
        let modified = event
            .state()
            .intersects(ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK);
        match event.button() {
            // Clic sobre una selección múltiple: se espera a soltar, por si empieza a arrastrar.
            1 if event.event_type() == gdk::EventType::ButtonPress
                && !modified
                && was_selected
                && selection.count_selected_rows() > 1 =>
            {
                self.press_path.replace(row);
                Propagation::Stop
            }
            3 => {
                if let Some(row) = row.filter(|_| !was_selected) {
                    selection.unselect_all();
                    selection.select_path(&row);
                }
                self.popup(event);
                Propagation::Stop
            }
            _ => Propagation::Proceed,
        }
    }

    fn popup(self: &Rc<Self>, event: &gdk::EventButton) {
        let rows = self.selected();
        let trash = self.in_trash();
        let (none, ctrl, shift) = (
            ModifierType::empty(),
            ModifierType::CONTROL_MASK,
            ModifierType::SHIFT_MASK,
        );
        // Texto, acción, tecla y modificadores; cada grupo va separado.
        let mut groups: Vec<Vec<(&str, Action, &str, ModifierType)>> = Vec::new();
        if let Some(first) = rows.first() {
            let single = rows.len() == 1;
            let open = if single && self.plays_here(first) {
                "Reproducir"
            } else {
                "Abrir"
            };
            let mut group: Vec<(&str, Action, &str, ModifierType)> =
                vec![(open, Self::open_selected, "Return", none)];
            if single && !first.is_dir {
                group.push(("Abrir con…", Self::open_with_selected, "", none));
            }
            if single && first.is_dir && !trash {
                group.push(("Abrir en terminal", Self::open_terminal, "", none));
            }
            groups.push(group);
            if single && !first.is_dir && !trash && fs::is_wallpaper(&first.path) {
                groups.push(vec![(
                    "Poner como fondo de pantalla",
                    Self::set_wallpaper,
                    "",
                    none,
                )]);
            }
        }
        if !rows.is_empty() && rows.iter().all(|row| self.is_archive(row)) {
            groups.push(vec![
                ("Extraer aquí", Self::extract_here, "", none),
                ("Extraer en…", Self::extract_to, "", none),
            ]);
        }
        if trash {
            if !rows.is_empty() {
                groups.push(vec![("Restaurar", Self::restore_selected, "", none)]);
            }
        } else {
            let mut edit: Vec<(&str, Action, &str, ModifierType)> = Vec::new();
            if !rows.is_empty() {
                edit.push(("Copiar", Self::copy, "c", ctrl));
                edit.push(("Cortar", Self::cut, "x", ctrl));
                edit.push(("Copiar ruta", Self::copy_path, "", none));
            }
            if !self.clipboard.borrow().0.is_empty() {
                edit.push(("Pegar", Self::paste, "v", ctrl));
            }
            if rows.len() == 1 {
                edit.push(("Renombrar…", Self::rename, "F2", none));
            }
            if !edit.is_empty() {
                groups.push(edit);
            }
            groups.push(vec![(
                "Nueva carpeta…",
                Self::new_folder,
                "n",
                ctrl | shift,
            )]);
        }
        const DELETE: &str = "Eliminar definitivamente…";
        if rows.is_empty() {
            let mut tail: Vec<(&str, Action, &str, ModifierType)> = Vec::new();
            if !trash && !self.folders().is_empty() {
                tail.push((
                    "Calcular tamaño de las carpetas",
                    Self::measure_all_folders,
                    "",
                    none,
                ));
            }
            tail.push(("Actualizar", Self::refresh, "F5", none));
            groups.push(tail);
        } else {
            let mut danger: Vec<(&str, Action, &str, ModifierType)> = Vec::new();
            if !trash {
                danger.push(("Mover a la papelera", Self::trash_selected, "Delete", none));
            }
            danger.push((DELETE, Self::delete_selected, "Delete", shift));
            groups.push(danger);
            if rows.len() == 1 {
                groups.push(vec![("Propiedades", Self::properties, "", none)]);
            }
        }

        let menu = self.context_menu();
        for (index, group) in groups.into_iter().enumerate() {
            if index > 0 {
                menu.append(&gtk::SeparatorMenuItem::new());
            }
            for (label, action, key, modifiers) in group {
                let item = gtk::MenuItem::with_label(label);
                if let Some(text) = item
                    .child()
                    .and_downcast::<gtk::AccelLabel>()
                    .filter(|_| !key.is_empty())
                {
                    text.set_accel(*gdk::keys::Key::from_name(key), modifiers);
                }
                if label == DELETE {
                    item.style_context().add_class("danger");
                }
                item.connect_activate(clone!(
                    #[weak(rename_to = this)]
                    self,
                    move |_| action(&this)
                ));
                menu.append(&item);
            }
            if let (0, [entry], false) = (index, rows.as_slice(), trash) {
                if entry.is_dir {
                    menu.append(&self.pin_item("Anclar en", &entry.path));
                }
            }
        }
        menu.show_all();
        menu.popup_at_pointer(Some(event));
    }

    fn context_menu(&self) -> gtk::Menu {
        let menu = gtk::Menu::new();
        menu.style_context().add_class("explorer-menu");
        menu.set_attach_widget(Some(&self.window));
        menu
    }

    fn filter_prefix(self: &Rc<Self>, prefix: String) {
        let filtering = !prefix.is_empty();
        self.prefix.replace(prefix);
        self.prefix_time.set(Instant::now());
        self.reload();
        self.focus_view();
        // Así Intro abre la primera coincidencia.
        let first = self
            .entries
            .borrow()
            .first()
            .map(|entry| entry.path.clone());
        if let Some(path) = first.filter(|_| filtering) {
            self.select_paths(&[path]);
        }
    }

    /// Una letra sobre la lista la filtra por cómo empiezan los nombres.
    fn type_prefix(self: &Rc<Self>, event: &gdk::EventKey) -> Propagation {
        let shortcuts = ModifierType::CONTROL_MASK
            | ModifierType::MOD1_MASK
            | ModifierType::MOD4_MASK
            | ModifierType::SUPER_MASK;
        let Some(char) = event
            .keyval()
            .to_unicode()
            .filter(|char| !char.is_control())
        else {
            return Propagation::Proceed;
        };
        let mut prefix = self.prefix.borrow().clone();
        if self.prefix_time.get().elapsed() >= TYPING_PAUSE {
            prefix.clear();
        }
        // Un espacio suelto no filtra: pulsa el botón que tenga el foco.
        if event.state().intersects(shortcuts) || (prefix.is_empty() && char.is_whitespace()) {
            return Propagation::Proceed;
        }
        prefix.push(char);
        self.filter_prefix(prefix);
        Propagation::Stop
    }

    fn on_key(self: &Rc<Self>, event: &gdk::EventKey) -> Propagation {
        let key = event.keyval().name().unwrap_or_default().to_lowercase();
        let state = event.state();
        let ctrl = state.contains(ModifierType::CONTROL_MASK);
        let alt = state.contains(ModifierType::MOD1_MASK);
        let shift = state.contains(ModifierType::SHIFT_MASK);
        let searching = self.search.has_focus();
        if searching || self.path_entry.has_focus() {
            if key != "escape" {
                return Propagation::Proceed;
            }
            if searching && !self.search.text().is_empty() {
                self.search.set_text("");
            } else {
                self.show_crumbs();
                self.focus_view();
            }
            return Propagation::Stop;
        }
        let filtering = !self.prefix.borrow().is_empty();
        match key.as_str() {
            "left" if alt => self.back(),
            "right" if alt => self.forward(),
            "up" if alt => self.up(),
            "escape" if filtering => self.filter_prefix(String::new()),
            "backspace" if filtering => {
                let mut prefix = self.prefix.borrow().clone();
                prefix.pop();
                self.filter_prefix(prefix);
            }
            "backspace" | "back" => self.up(),
            "1" if ctrl => self.set_view_mode(ViewMode::List),
            "2" if ctrl => self.set_view_mode(ViewMode::Icons),
            "l" if ctrl => self.edit_path(),
            "n" if ctrl && shift => self.new_folder(),
            "f" if ctrl => self.search.grab_focus(),
            "h" if ctrl => self
                .hidden_button
                .set_active(!self.hidden_button.is_active()),
            "c" if ctrl => self.copy(),
            "x" if ctrl => self.cut(),
            "v" if ctrl => self.paste(),
            "f2" => self.rename(),
            "f5" => self.refresh(),
            "f9" => self
                .details_button
                .set_active(!self.details_button.is_active()),
            "return" | "kp_enter" => self.open_selected(),
            "delete" | "kp_delete" if shift || self.in_trash() => self.delete_selected(),
            "delete" | "kp_delete" => self.trash_selected(),
            _ => return self.type_prefix(event),
        }
        Propagation::Stop
    }

    // --- Diálogos -----------------------------------------------------------

    fn form_dialog(&self, title: &str, accept: &str) -> gtk::Dialog {
        let dialog = gtk::Dialog::with_buttons(
            Some(title),
            Some(&self.window),
            gtk::DialogFlags::empty(),
            &[("Cancelar", gtk::ResponseType::Cancel)],
        );
        style_dialog(&dialog);
        dialog
            .add_button(accept, gtk::ResponseType::Ok)
            .style_context()
            .add_class("suggested-action");
        dialog.set_default_response(gtk::ResponseType::Ok);
        dialog
    }

    fn prompt(&self, title: &str, label: &str, text: &str, secret: bool) -> Option<String> {
        let dialog = self.form_dialog(title, "Aceptar");
        dialog.set_default_size(380, 130);
        let area = dialog.content_area();
        area.set_border_width(16);
        area.set_spacing(10);
        let caption = gtk::Label::new(Some(label));
        caption.set_xalign(0.0);
        area.add(&caption);
        let entry = gtk::Entry::new();
        entry.set_text(text);
        entry.set_activates_default(true);
        entry.set_visibility(!secret);
        area.add(&entry);
        dialog.show_all();
        // Al renombrar se selecciona el nombre sin la extensión.
        let stem = Path::new(text)
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy();
        entry.select_region(0, stem.chars().count() as i32);
        let (response, name) = run_form(&dialog, || entry.text().into());
        (response == gtk::ResponseType::Ok).then_some(name)
    }

    fn message_dialog(
        &self,
        kind: gtk::MessageType,
        buttons: gtk::ButtonsType,
        text: &str,
    ) -> gtk::MessageDialog {
        let dialog = gtk::MessageDialog::new(
            Some(&self.window),
            gtk::DialogFlags::empty(),
            kind,
            buttons,
            text,
        );
        style_dialog(&dialog);
        dialog
    }

    fn error(&self, text: &str) {
        run_dialog(&self.message_dialog(gtk::MessageType::Error, gtk::ButtonsType::Close, text));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_columns_fill_the_width() {
        for width in 0..2000 {
            let gap = column_gap(width, 160);
            let columns = (width + gap) / (160 + gap);
            assert!(gap >= ICON_GAP);
            // Con dos columnas o más solo queda el resto de la división.
            if width >= 2 * 160 + ICON_GAP {
                let left = width - columns * 160 - (columns - 1) * gap;
                assert!((0..columns).contains(&left), "{width}: sobran {left}");
            }
        }
    }
}
