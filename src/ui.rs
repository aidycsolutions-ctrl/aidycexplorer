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
use std::time::{Duration, Instant, UNIX_EPOCH};

use gtk::gdk::{DragAction, Key, ModifierType};
use gtk::gdk_pixbuf::Pixbuf;
use gtk::gio::{self, prelude::*};
use gtk::glib::{self, clone, Propagation};
use gtk::prelude::*;
use gtk::{gdk, graphene, pango};

use crate::archives;
use crate::disks;
use crate::fs::{self, count, human_size, DirEntry, Location};
use crate::player;
use crate::settings::{self, Section};
use crate::sizes::FolderSizer;
use crate::wallpaper;

/// Archivos copiados o cortados en otra app; el primero dice cuál de las dos cosas.
const COPIED_FILES: [&str; 2] = ["x-special/gnome-copied-files", "text/uri-list"];
const LIST_ICON: i32 = 24;
const ICON_VIEW_SIZE: i32 = 64;
const THUMB_SIZE: i32 = 80;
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
    /// Sin columna: se elige en el menú.
    Created,
}

/// Cómo se escribe cada orden en las preferencias.
const SORT_NAMES: [(Sort, &str); 5] = [
    (Sort::Name, "name"),
    (Sort::Size, "size"),
    (Sort::Kind, "kind"),
    (Sort::Mtime, "mtime"),
    (Sort::Created, "created"),
];

/// «Ordenar por ▸»: texto, orden y si va al revés. Cada pareja va separada.
const SORT_MENU: [[(&str, Sort, bool); 2]; 5] = [
    [
        ("Nombre (A-Z)", Sort::Name, false),
        ("Nombre (Z-A)", Sort::Name, true),
    ],
    [
        ("Modificación (lo más reciente primero)", Sort::Mtime, true),
        ("Modificación (lo más antiguo primero)", Sort::Mtime, false),
    ],
    [
        ("Creación (lo más reciente primero)", Sort::Created, true),
        ("Creación (lo más antiguo primero)", Sort::Created, false),
    ],
    [
        ("Tamaño (lo más grande primero)", Sort::Size, true),
        ("Tamaño (lo más pequeño primero)", Sort::Size, false),
    ],
    [
        ("Tipo (A-Z)", Sort::Kind, false),
        ("Tipo (Z-A)", Sort::Kind, true),
    ],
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
    /// Los nombres de `entries`, en el mismo orden: la fila N es `entries[N]`.
    names: gtk::StringList,
    selection: gtk::MultiSelection,
    list_view: gtk::ColumnView,
    icon_view: gtk::GridView,
    columns: Vec<(Sort, gtk::ColumnViewColumn)>,
    /// La última etiqueta de tamaño que mostró cada fila.
    size_labels: RefCell<HashMap<u32, gtk::Label>>,
    thumbnails: RefCell<HashMap<PathBuf, gdk::Texture>>,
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
    drag_source: gtk::DragSource,
    /// La carpeta marcada mientras se arrastra algo por encima.
    drop_row: RefCell<Option<gtk::Widget>>,
    /// La selección o los botones cambian por código, no por el usuario.
    syncing: Cell<bool>,
    details_wanted: Cell<bool>,
    details_forced: Cell<bool>,
    layout_width: Cell<i32>,
}

pub fn run(argument: Option<&OsStr>) {
    install_style();
    gtk::Window::set_default_icon_name("aidycexplorer");
    let explorer = Explorer::new();
    let last = explorer.restore_settings();
    let (location, select) = fs::resolve_start(argument.or(last.as_deref().map(OsStr::new)));
    explorer.navigate(location, select);
    explorer
        .preview_box
        .set_visible(explorer.details_wanted.get());
    let main = glib::MainLoop::new(None, false);
    // `destroy` no sirve: espera a que nadie guarde la ventana, y la guarda `Explorer`.
    explorer.window.connect_close_request(clone!(
        #[weak]
        explorer,
        #[strong]
        main,
        #[upgrade_or]
        Propagation::Proceed,
        move |_| {
            explorer.sizer.close();
            explorer.stop_extractions();
            // Cerrar el explorador no corta la música: se sale al cerrar el reproductor.
            match player::window() {
                Some(player) => {
                    let main = main.clone();
                    player.connect_close_request(move |_| {
                        main.quit();
                        Propagation::Proceed
                    });
                }
                None => main.quit(),
            }
            Propagation::Proceed
        }
    ));
    explorer.window.present();
    explorer.focus_view();
    main.run();
}

/// Los archivos que otra app tiene en el portapapeles y si los cortó; nada si es otra cosa.
async fn copied_elsewhere() -> Result<(Vec<PathBuf>, bool), glib::Error> {
    let clipboard = display().clipboard();
    let formats = clipboard.formats();
    if !COPIED_FILES
        .iter()
        .any(|kind| formats.contain_mime_type(kind))
    {
        return Ok(Default::default());
    }
    let (stream, _) = clipboard
        .read_future(&COPIED_FILES, glib::Priority::DEFAULT)
        .await?;
    let content = gio::MemoryOutputStream::new_resizable();
    let close =
        gio::OutputStreamSpliceFlags::CLOSE_SOURCE | gio::OutputStreamSpliceFlags::CLOSE_TARGET;
    content
        .splice_future(&stream, close, glib::Priority::DEFAULT)
        .await?;
    Ok(fs::parse_copied(&String::from_utf8_lossy(
        &content.steal_as_bytes(),
    )))
}

fn display() -> gdk::Display {
    gdk::Display::default().expect("GTK ya se inició")
}

fn icon_theme() -> gtk::IconTheme {
    gtk::IconTheme::for_display(&display())
}

fn install_style() {
    let settings = gtk::Settings::for_display(&display());
    prefer_aidycos_icons(&settings);
    disable_hinting(&settings);
    let css = gtk::CssProvider::new();
    css.load_from_string(include_str!("style.css"));
    gtk::style_context_add_provider_for_display(
        &display(),
        &css,
        gtk::STYLE_PROVIDER_PRIORITY_USER,
    );
}

/// Usa los iconos de AidyCOS si la sesión sigue con un tema antiguo; un tema moderno
/// elegido por el usuario se respeta.
fn prefer_aidycos_icons(settings: &gtk::Settings) {
    let current = settings
        .gtk_icon_theme_name()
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
            settings.set_gtk_icon_theme_name(Some("AidyCOS"));
            return;
        }
    }
}

/// Con el ajuste fino de las letras (hinting), GTK 4 deja píxeles sueltos del texto anterior
/// al redibujar por GPU.
fn disable_hinting(settings: &gtk::Settings) {
    settings.set_gtk_xft_hinting(0);
    // Desde GTK 4.16 lo anterior solo cuenta si las letras se ajustan «a mano».
    let manual = settings
        .find_property("gtk-font-rendering")
        .and_then(|mode| glib::EnumClass::with_type(mode.value_type()))
        .and_then(|modes| modes.to_value_by_nick("manual"));
    if let Some(manual) = manual {
        settings.set_property_from_value("gtk-font-rendering", &manual);
    }
}

// --- Piezas sueltas ---------------------------------------------------------

fn logo(size: i32) -> gtk::Image {
    let bytes = glib::Bytes::from_static(include_bytes!("../aidycexplorer.png"));
    let image = gtk::Image::new();
    image.set_paintable(gdk::Texture::from_bytes(&bytes).ok().as_ref());
    image.set_pixel_size(size);
    image
}

pub fn icon_button(name: &str, tooltip: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(name);
    button.set_tooltip_text(Some(tooltip));
    button
}

fn icon_toggle(name: &str, tooltip: &str) -> gtk::ToggleButton {
    let button = gtk::ToggleButton::new();
    button.set_icon_name(name);
    button.set_tooltip_text(Some(tooltip));
    button
}

fn linked(buttons: &[&gtk::Widget]) -> gtk::Box {
    let group = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    group.add_css_class("linked");
    for button in buttons {
        group.append(*button);
    }
    group
}

fn left_label(text: &str, class: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.add_css_class(class);
    label
}

/// Casilla de texto de una columna.
fn text_cell(xalign: f32) -> gtk::Label {
    let label = left_label("", "cell-text");
    label.set_xalign(xalign);
    label.set_ellipsize(pango::EllipsizeMode::End);
    label
}

/// Icono y nombre, en fila para la lista o en columna para los iconos.
fn named_cell(orientation: gtk::Orientation, spacing: i32) -> gtk::Box {
    let cell = gtk::Box::new(orientation, spacing);
    cell.append(&gtk::Image::new());
    cell.append(&gtk::Label::new(None));
    cell
}

fn icon_cell() -> gtk::Box {
    let cell = named_cell(gtk::Orientation::Vertical, 6);
    if let (Some(image), Some(label)) = cell_parts(cell.upcast_ref()) {
        image.set_size_request(THUMB_SIZE, THUMB_SIZE);
        label.set_justify(gtk::Justification::Center);
        label.set_wrap(true);
        label.set_wrap_mode(pango::WrapMode::WordChar);
        label.set_lines(3);
        label.set_ellipsize(pango::EllipsizeMode::End);
        label.set_width_chars(13);
        label.set_max_width_chars(13);
    }
    cell
}

fn cell_parts(cell: &gtk::Widget) -> (Option<gtk::Image>, Option<gtk::Label>) {
    (
        cell.first_child().and_downcast(),
        cell.last_child().and_downcast(),
    )
}

fn scrolled(child: &impl IsA<gtk::Widget>, horizontal: gtk::PolicyType) -> gtk::ScrolledWindow {
    let scroll = gtk::ScrolledWindow::new();
    scroll.set_policy(horizontal, gtk::PolicyType::Automatic);
    scroll.set_child(Some(child));
    scroll
}

fn base_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// Una imagen ya reducida. Se puede leer en otro hilo; la textura se crea en el principal.
struct Pixels {
    bytes: glib::Bytes,
    size: (i32, i32),
    stride: i32,
    alpha: bool,
}

impl Pixels {
    fn read(path: &Path, size: i32) -> Option<Self> {
        if !fs::is_image(path) || !path.is_file() {
            return None;
        }
        let image = Pixbuf::from_file_at_scale(path, size, size, true).ok()?;
        Some(Self {
            bytes: image.read_pixel_bytes(),
            size: (image.width(), image.height()),
            stride: image.rowstride(),
            alpha: image.has_alpha(),
        })
    }

    fn texture(self) -> gdk::Texture {
        let format = if self.alpha {
            gdk::MemoryFormat::R8g8b8a8
        } else {
            gdk::MemoryFormat::R8g8b8
        };
        let (width, height) = self.size;
        gdk::MemoryTexture::new(width, height, format, &self.bytes, self.stride as usize).upcast()
    }
}

fn image_at(path: &Path, size: i32) -> Option<gdk::Texture> {
    Pixels::read(path, size).map(Pixels::texture)
}

/// El icono propio de una carpeta, o el normal si no tiene o ya no se puede mostrar.
fn folder_icon_or_default(custom: Option<&str>) -> &str {
    let usable = |icon: &&str| {
        if icon.starts_with('/') {
            fs::is_image(Path::new(icon)) && Path::new(icon).is_file()
        } else {
            icon_theme().has_icon(icon)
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

/// Muestra un icono del tema o, si es una ruta, la imagen.
fn set_icon(image: &gtk::Image, icon: &str, size: i32) {
    image.set_pixel_size(size);
    if icon.starts_with('/') {
        match image_at(Path::new(icon), size) {
            Some(texture) => image.set_paintable(Some(&texture)),
            None => image.set_icon_name(Some("folder")),
        }
    } else if icon_theme().has_icon(icon) {
        image.set_icon_name(Some(icon));
    } else {
        image.set_icon_name(Some("text-x-generic"));
    }
}

fn has_focus_inside(widget: &impl IsA<gtk::Widget>) -> bool {
    widget.state_flags().contains(gtk::StateFlags::FOCUS_WITHIN)
}

/// Con un menú o un globo abierto, las teclas son suyas.
pub fn popover_has_focus(window: &gtk::Window) -> bool {
    gtk::prelude::GtkWindowExt::focus(window)
        .and_then(|focus| focus.native())
        .is_some_and(|native| native != *window.upcast_ref::<gtk::Native>())
}

/// Con qué se cerró un diálogo; cerrarlo sin elegir cuenta como `Cancel`.
#[derive(Clone, Copy, PartialEq)]
pub enum Answer {
    Cancel,
    Accept,
    Other,
    Reset,
}

pub struct Dialog {
    window: gtk::Window,
    area: gtk::Box,
    buttons: gtk::Box,
    answer: Rc<Cell<Answer>>,
}

impl Dialog {
    fn new(parent: &gtk::Window, title: &str) -> Self {
        let window = gtk::Window::new();
        window.set_title(Some(title));
        window.set_transient_for(Some(parent));
        window.set_modal(true);
        window.set_destroy_with_parent(true);
        window.add_css_class("aidycexplorer");
        window.add_css_class("explorer-dialog");
        let area = gtk::Box::new(gtk::Orientation::Vertical, 10);
        area.set_vexpand(true);
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        buttons.set_halign(gtk::Align::End);
        let root = gtk::Box::new(gtk::Orientation::Vertical, 16);
        root.add_css_class("dialog-body");
        root.append(&area);
        root.append(&buttons);
        window.set_child(Some(&root));
        let keys = gtk::EventControllerKey::new();
        // Antes que el buscador, que se quedaría con el Esc.
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(clone!(
            #[weak]
            window,
            #[upgrade_or]
            Propagation::Proceed,
            move |_, key, _, _| {
                if key != Key::Escape {
                    return Propagation::Proceed;
                }
                window.close();
                Propagation::Stop
            }
        ));
        window.add_controller(keys);
        Self {
            window,
            area,
            buttons,
            answer: Rc::new(Cell::new(Answer::Cancel)),
        }
    }

    /// Un aviso o una pregunta; `detail` va debajo, si lo hay.
    pub fn message(parent: &gtk::Window, text: &str, detail: &str) -> Self {
        let dialog = Self::new(parent, "AidyCExplorer");
        for (text, class) in [(text, "dialog-text"), (detail, "dialog-detail")] {
            if !text.is_empty() {
                let label = left_label(text, class);
                label.set_wrap(true);
                label.set_wrap_mode(pango::WrapMode::WordChar);
                label.set_width_chars(36);
                label.set_max_width_chars(64);
                dialog.area.append(&label);
            }
        }
        dialog
    }

    pub fn button(&self, label: &str, class: &str, answer: Answer) -> gtk::Button {
        let button = gtk::Button::with_label(label);
        if !class.is_empty() {
            button.add_css_class(class);
        }
        let (window, given) = (self.window.downgrade(), self.answer.clone());
        button.connect_clicked(move |_| {
            given.set(answer);
            if let Some(window) = window.upgrade() {
                window.close();
            }
        });
        self.buttons.append(&button);
        button
    }

    /// El botón que pulsa Intro.
    fn set_default(&self, button: &gtk::Button) {
        self.window.set_default_widget(Some(button));
        button.grab_focus();
    }

    /// Lo muestra y espera la respuesta. Después sus campos se pueden seguir leyendo.
    pub async fn run(&self) -> Answer {
        let given = self.answer.clone();
        gio::GioFuture::new(&self.window, move |window, _, reply| {
            let reply = Cell::new(Some(reply));
            window.connect_close_request(move |_| {
                if let Some(reply) = reply.take() {
                    reply.resolve(given.get());
                }
                Propagation::Proceed
            });
            window.present();
        })
        .await
    }
}

/// Menú contextual. Cada entrada llama a su propia acción de `actions`.
struct ContextMenu {
    model: gio::Menu,
    group: gio::Menu,
    actions: gio::SimpleActionGroup,
    /// Entrada en rojo, que el modelo no sabe pintar.
    danger: Option<gtk::Button>,
}

impl ContextMenu {
    fn new() -> Self {
        let menu = Self {
            model: gio::Menu::new(),
            group: gio::Menu::new(),
            actions: gio::SimpleActionGroup::new(),
            danger: None,
        };
        menu.model.append_section(None, &menu.group);
        menu
    }

    /// Lo siguiente va detrás de una línea.
    fn separate(&mut self) {
        self.group = gio::Menu::new();
        self.model.append_section(None, &self.group);
    }

    /// Añade a `menu` (un grupo o un submenú) una entrada con su tecla, si tiene.
    fn add(&self, menu: &gio::Menu, label: &str, accel: &str, action: impl Fn() + 'static) {
        let name = format!("item{}", self.actions.list_actions().len());
        let entry = gio::SimpleAction::new(&name, None);
        entry.connect_activate(move |_, _| action());
        self.actions.add_action(&entry);
        // En un menú, un guion bajo suelto marcaría la letra siguiente.
        let item = gio::MenuItem::new(
            Some(&label.replace('_', "__")),
            Some(&format!("menu.{name}")),
        );
        if !accel.is_empty() {
            item.set_attribute_value("accel", Some(&accel.to_variant()));
        }
        menu.append_item(&item);
    }

    fn add_danger(&mut self, label: &str, accel: &str, action: impl Fn() + 'static) {
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 24);
        let text = left_label(label, "danger-label");
        text.set_hexpand(true);
        content.append(&text);
        if let Some((key, modifiers)) = gtk::accelerator_parse(accel) {
            let keys = gtk::accelerator_get_label(key, modifiers);
            content.append(&left_label(&keys, "accelerator"));
        }
        let button = gtk::Button::new();
        button.set_child(Some(&content));
        button.add_css_class("danger");
        button.connect_clicked(move |button| {
            if let Some(popover) = button.ancestor(gtk::Popover::static_type()) {
                popover.downcast::<gtk::Popover>().unwrap().popdown();
            }
            action();
        });
        let item = gio::MenuItem::new(None, None);
        item.set_attribute_value("custom", Some(&"danger".to_variant()));
        self.group.append_item(&item);
        self.danger = Some(button);
    }

    /// Lo abre en el punto (`x`, `y`) de `widget`; cuelga de `root`, que no cambia.
    fn popup(self, root: &gtk::Widget, widget: &impl IsA<gtk::Widget>, x: f64, y: f64) {
        let popover = gtk::PopoverMenu::from_model_full(&self.model, gtk::PopoverMenuFlags::NESTED);
        if let Some(danger) = &self.danger {
            popover.add_child(danger, "danger");
        }
        popover.add_css_class("explorer-menu");
        popover.insert_action_group("menu", Some(&self.actions));
        popover.set_has_arrow(false);
        popover.set_halign(gtk::Align::Start);
        popover.set_parent(root);
        let point = graphene::Point::new(x as f32, y as f32);
        let point = widget.compute_point(root, &point).unwrap_or(point);
        popover.set_pointing_to(Some(&gdk::Rectangle::new(
            point.x() as i32,
            point.y() as i32,
            1,
            1,
        )));
        // La acción elegida llega después de cerrarse.
        popover.connect_closed(|popover| {
            let popover = popover.clone();
            glib::idle_add_local_once(move || popover.unparent());
        });
        popover.popup();
    }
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
        let window = gtk::Window::new();
        window.set_default_size(1180, 700);
        window.add_css_class("aidycexplorer");

        let names = gtk::StringList::new(&[]);
        let selection = gtk::MultiSelection::new(Some(names.clone()));
        let list_view = gtk::ColumnView::new(None::<gtk::MultiSelection>);
        let icon_view =
            gtk::GridView::new(None::<gtk::MultiSelection>, None::<gtk::ListItemFactory>);
        icon_view.set_max_columns(40);
        icon_view.set_enable_rubberband(true);

        let columns = [
            ("Nombre", Sort::Name, -1),
            ("Tamaño", Sort::Size, 110),
            ("Tipo", Sort::Kind, 150),
            ("Modificado", Sort::Mtime, 150),
        ]
        .map(|(title, sort, width)| {
            let column = gtk::ColumnViewColumn::new(Some(title), None::<gtk::ListItemFactory>);
            column.set_resizable(true);
            column.set_expand(sort == Sort::Name);
            column.set_fixed_width(width);
            // Ordena `sort_entries`; esto solo hace que la cabecera se pueda pulsar.
            column.set_sorter(Some(&gtk::CustomSorter::new(|_, _| gtk::Ordering::Equal)));
            list_view.append_column(&column);
            (sort, column)
        })
        .into();

        let preview_rows = ["Tamaño", "Contenido", "Modificado", "Ubicación"].map(|key| {
            let name = left_label(key, "meta-key");
            name.set_yalign(0.0);
            let value = left_label("", "meta-value");
            value.set_hexpand(true);
            value.set_wrap(true);
            value.set_wrap_mode(pango::WrapMode::WordChar);
            value.set_max_width_chars(22);
            value.set_selectable(true);
            value.set_focusable(false);
            (name, value)
        });

        let explorer = Rc::new(Self {
            window,
            names,
            selection,
            list_view,
            icon_view,
            columns,
            size_labels: RefCell::default(),
            thumbnails: RefCell::default(),
            view_stack: gtk::Stack::new(),
            places: gtk::ListBox::new(),
            logo: logo(30),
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
            drag_source: gtk::DragSource::new(),
            drop_row: RefCell::default(),
            syncing: Cell::new(false),
            details_wanted: Cell::new(true),
            details_forced: Cell::new(false),
            layout_width: Cell::new(0),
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
            self.mark_sort();
        });
        self.attach_model();
        keys.string(settings::VIEW, "folder").ok().map(Into::into)
    }

    /// Pone la flecha en la cabecera por la que se ordena; `Created` no tiene.
    fn mark_sort(&self) {
        let column = self
            .columns
            .iter()
            .find(|(sort, _)| *sort == self.sort.get());
        let order = if self.sort_desc.get() {
            gtk::SortType::Descending
        } else {
            gtk::SortType::Ascending
        };
        self.list_view
            .sort_by_column(column.map(|(_, column)| column), order);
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

    /// Crea las casillas con `make` y las llena con `fill`, que recibe también la fila.
    fn factory<W: IsA<gtk::Widget>>(
        self: &Rc<Self>,
        make: fn() -> W,
        fill: fn(&Rc<Self>, &DirEntry, u32, &gtk::Widget),
    ) -> gtk::SignalListItemFactory {
        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(move |_, item| {
            if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
                item.set_child(Some(&make()));
            }
        });
        factory.connect_bind(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, item| {
                let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                    return;
                };
                let row = item.position();
                let entry = this.entries.borrow().get(row as usize).cloned();
                if let (Some(entry), Some(cell)) = (entry, item.child()) {
                    // De aquí saca `row_at` la fila que hay bajo el puntero.
                    cell.set_widget_name(&row.to_string());
                    fill(&this, &entry, row, &cell);
                }
            }
        ));
        factory
    }

    fn build_views(self: &Rc<Self>) {
        fn write(cell: &gtk::Widget, text: &str) {
            if let Some(label) = cell.downcast_ref::<gtk::Label>() {
                label.set_text(text);
            }
        }
        for (sort, column) in &self.columns {
            let factory = match sort {
                Sort::Name => self.factory(
                    || {
                        let cell = named_cell(gtk::Orientation::Horizontal, 12);
                        if let (_, Some(label)) = cell_parts(cell.upcast_ref()) {
                            label.set_ellipsize(pango::EllipsizeMode::End);
                            label.set_width_chars(16);
                            label.set_xalign(0.0);
                            label.set_hexpand(true);
                        }
                        cell
                    },
                    |_, entry, _, cell| {
                        if let (Some(image), Some(label)) = cell_parts(cell) {
                            set_icon(&image, icon_of(entry), LIST_ICON);
                            label.set_text(&entry.name);
                        }
                    },
                ),
                Sort::Size => self.factory(
                    || text_cell(1.0),
                    |this, entry, row, cell| {
                        write(cell, &this.size_text(entry));
                        if let Some(label) = cell.downcast_ref::<gtk::Label>() {
                            this.size_labels.borrow_mut().insert(row, label.clone());
                        }
                    },
                ),
                Sort::Kind => self.factory(
                    || text_cell(0.0),
                    |_, entry, _, cell| write(cell, &fs::kind_label(&entry.path, entry.is_dir)),
                ),
                Sort::Mtime => self.factory(
                    || text_cell(0.0),
                    |_, entry, _, cell| write(cell, &fs::friendly_mtime(entry.mtime)),
                ),
                Sort::Created => continue,
            };
            column.set_factory(Some(&factory));
        }
        let factory = self.factory(icon_cell, |this, entry, _, cell| {
            if let (Some(image), Some(label)) = cell_parts(cell) {
                set_icon(&image, icon_of(entry), ICON_VIEW_SIZE);
                label.set_text(&entry.name);
                if !entry.is_dir && fs::is_image(&entry.path) {
                    this.show_thumbnail(cell, &image, &entry.path);
                }
            }
        });
        self.icon_view.set_factory(Some(&factory));
    }

    /// Cambia el icono por la miniatura; se lee en otro hilo para no trabar la ventana.
    fn show_thumbnail(self: &Rc<Self>, cell: &gtk::Widget, image: &gtk::Image, path: &Path) {
        if let Some(texture) = self.thumbnails.borrow().get(path) {
            image.set_pixel_size(THUMB_SIZE);
            image.set_paintable(Some(texture));
            return;
        }
        let path = path.to_owned();
        glib::spawn_future_local(clone!(
            #[weak(rename_to = this)]
            self,
            #[weak]
            cell,
            #[weak]
            image,
            async move {
                let file = path.clone();
                let read = gio::spawn_blocking(move || Pixels::read(&file, THUMB_SIZE)).await;
                let Ok(Some(pixels)) = read else { return };
                let texture = pixels.texture();
                // Mientras tanto, la casilla pudo pasar a mostrar otro archivo.
                let row: Option<usize> = cell.widget_name().parse().ok();
                let entries = this.entries.borrow();
                if row
                    .and_then(|row| entries.get(row))
                    .is_some_and(|entry| entry.path == path)
                {
                    image.set_pixel_size(THUMB_SIZE);
                    image.set_paintable(Some(&texture));
                }
                this.thumbnails.borrow_mut().insert(path, texture);
            }
        ));
    }

    fn build(self: &Rc<Self>) {
        self.build_views();
        self.view_stack.add_named(
            &scrolled(&self.list_view, gtk::PolicyType::Automatic),
            Some("list"),
        );
        self.view_stack.add_named(
            &scrolled(&self.icon_view, gtk::PolicyType::Never),
            Some("icons"),
        );
        self.view_stack
            .add_named(&self.build_empty_state(), Some("empty"));

        self.places.set_header_func(|row, before| {
            // El nombre del widget guarda la sección de cada fila.
            let section = row.widget_name();
            if before.is_some_and(|before| before.widget_name() == section) {
                row.set_header(gtk::Widget::NONE);
            } else if row.header().is_none() {
                let header = left_label(&section.to_uppercase(), "places-header");
                header.set_ellipsize(pango::EllipsizeMode::End);
                row.set_header(Some(&header));
            }
        });
        let sidebar = scrolled(&self.places, gtk::PolicyType::Never);
        sidebar.set_size_request(190, -1);
        sidebar.add_css_class("explorer-sidebar");

        self.build_preview();
        let center = gtk::Paned::new(gtk::Orientation::Horizontal);
        center.set_start_child(Some(&self.view_stack));
        center.set_end_child(Some(&self.preview_box));
        center.set_resize_end_child(false);
        center.set_shrink_end_child(false);
        center.set_position(690);
        let pane = gtk::Paned::new(gtk::Orientation::Horizontal);
        pane.set_start_child(Some(&sidebar));
        pane.set_end_child(Some(&center));
        pane.set_resize_start_child(false);
        pane.set_shrink_start_child(false);
        pane.set_shrink_end_child(false);
        pane.set_vexpand(true);

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.append(&self.build_toolbar());
        root.append(&pane);
        root.append(&self.build_statusbar());
        self.window.set_child(Some(&root));

        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            Propagation::Proceed,
            move |_, key, _, state| this.on_key(key, state)
        ));
        self.window.add_controller(keys);
        self.window.connect_realize(clone!(
            #[weak(rename_to = this)]
            self,
            move |window| {
                let Some(surface) = window.surface() else {
                    return;
                };
                surface.connect_layout(clone!(
                    #[weak]
                    this,
                    move |_, width, _| {
                        if this.layout_width.replace(width) != width {
                            glib::idle_add_local_once(clone!(
                                #[weak]
                                this,
                                move || this.apply_compact_layout()
                            ));
                        }
                    }
                ));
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
        bar.add_css_class("explorer-toolbar");
        self.logo.set_margin_end(2);
        bar.append(&self.logo);

        self.on_click(&self.back_button, Self::back);
        self.on_click(&self.forward_button, Self::forward);
        self.on_click(&self.up_button, Self::up);
        let navigation = [&self.back_button, &self.forward_button, &self.up_button]
            .map(|button| button.upcast_ref());
        bar.append(&linked(&navigation));
        let home = icon_button("go-home-symbolic", "Carpeta personal");
        self.on_click(&home, Self::home);
        let refresh = icon_button("view-refresh-symbolic", "Actualizar (F5)");
        self.on_click(&refresh, Self::refresh);
        self.home_group.append(&home);
        self.home_group.append(&refresh);
        bar.append(&self.home_group);

        self.build_pathbar();
        bar.append(&self.pathbar);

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
        bar.append(&self.search);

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
        bar.append(&linked(&modes));

        self.on_toggle(&self.hidden_button, |this, _| this.reload());
        bar.append(&self.hidden_button);

        let new_folder = gtk::Button::new();
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        content.append(&gtk::Image::from_icon_name("folder-new-symbolic"));
        content.append(&self.new_folder_label);
        new_folder.set_child(Some(&content));
        new_folder.set_tooltip_text(Some("Crear una carpeta aquí (Ctrl+Mayús+N)"));
        self.on_click(&new_folder, Self::new_folder);
        bar.append(&new_folder);

        self.details_button.set_active(true);
        self.on_toggle(&self.details_button, |this, wanted| {
            this.details_wanted.set(wanted);
            // Pedido a mano en una ventana angosta: se respeta hasta que vuelva a ensancharse.
            this.details_forced.set(wanted && this.is_narrow());
            this.preview_box.set_visible(wanted);
            this.save_settings();
        });
        bar.append(&self.details_button);
        bar
    }

    /// Migas para volver a cualquier carpeta; Ctrl+L o el lápiz las cambia por un campo.
    fn build_pathbar(self: &Rc<Self>) {
        let holder = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        holder.add_css_class("explorer-pathbar");
        // Las migas pueden encogerse: se recortan por la izquierda y la actual sigue visible.
        let scroll = gtk::ScrolledWindow::new();
        scroll.set_policy(gtk::PolicyType::External, gtk::PolicyType::Never);
        scroll.set_propagate_natural_width(true);
        scroll.set_min_content_width(60);
        scroll.set_child(Some(&self.crumbs));
        scroll.hadjustment().connect_changed(|adjustment| {
            adjustment.set_value(adjustment.upper() - adjustment.page_size());
        });
        holder.append(&scroll);
        let filler = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        filler.set_hexpand(true);
        let click = gtk::GestureClick::new();
        click.connect_released(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, _, _, _| this.edit_path()
        ));
        filler.add_controller(click);
        holder.append(&filler);
        let edit = icon_button("document-edit-symbolic", "Escribir una ruta (Ctrl+L)");
        edit.add_css_class("crumb-edit");
        self.on_click(&edit, Self::edit_path);
        holder.append(&edit);

        self.path_entry.set_hexpand(true);
        self.path_entry.set_width_chars(6);
        self.path_entry
            .set_placeholder_text(Some("Escribe una ruta y pulsa Intro"));
        self.path_entry.connect_activate(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.go_to_typed_path()
        ));
        let focus = gtk::EventControllerFocus::new();
        focus.connect_leave(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.show_crumbs()
        ));
        self.path_entry.add_controller(focus);

        self.pathbar.set_hexpand(true);
        self.pathbar.add_named(&holder, Some("crumbs"));
        self.pathbar.add_named(&self.path_entry, Some("entry"));
    }

    fn build_empty_state(&self) -> gtk::Box {
        let content = gtk::Box::new(gtk::Orientation::Vertical, 10);
        content.add_css_class("explorer-empty");
        content.set_valign(gtk::Align::Center);
        content.set_halign(gtk::Align::Center);
        self.empty_icon.set_pixel_size(72);
        self.empty_title.add_css_class("empty-title");
        self.empty_title.set_ellipsize(pango::EllipsizeMode::End);
        self.empty_hint.add_css_class("empty-hint");
        self.empty_hint.set_justify(gtk::Justification::Center);
        self.empty_hint.set_wrap(true);
        content.append(&self.empty_icon);
        content.append(&self.empty_title);
        content.append(&self.empty_hint);
        content
    }

    fn build_preview(self: &Rc<Self>) {
        self.preview_image.set_halign(gtk::Align::Center);
        self.preview_image.set_valign(gtk::Align::Center);
        self.preview_image.set_vexpand(true);
        let frame = gtk::Box::new(gtk::Orientation::Vertical, 0);
        frame.add_css_class("explorer-preview-frame");
        frame.set_size_request(-1, 200);
        // Lo ocupa la imagen, no el espacio que sobre en el panel.
        frame.set_vexpand(false);
        frame.append(&self.preview_image);

        self.preview_kind.set_margin_top(6);
        self.preview_kind.set_margin_bottom(6);
        self.preview_title.set_wrap(true);
        self.preview_title.set_wrap_mode(pango::WrapMode::WordChar);
        self.preview_title.set_max_width_chars(26);
        self.preview_title.set_selectable(true);
        self.preview_title.set_focusable(false);
        self.preview_meta.set_wrap(true);
        self.preview_meta.set_max_width_chars(28);

        let grid = gtk::Grid::new();
        grid.set_column_spacing(12);
        grid.set_row_spacing(6);
        grid.set_margin_top(6);
        for (row, (name, value)) in self.preview_rows.iter().enumerate() {
            grid.attach(name, 0, row as i32, 1, 1);
            grid.attach(value, 1, row as i32, 1, 1);
        }

        self.preview_open.add_css_class("suggested-action");
        self.on_click(&self.preview_open, Self::open_selected);
        self.on_click(&self.preview_open_with, Self::open_with_selected);
        self.preview_actions.set_homogeneous(true);
        for button in [&self.preview_open, &self.preview_open_with] {
            button.set_hexpand(true);
            self.preview_actions.append(button);
        }

        let sizes = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        sizes.set_halign(gtk::Align::Center);
        sizes.append(&gtk::Image::from_icon_name("drive-harddisk-symbolic"));
        sizes.append(&gtk::Label::new(Some("Ver cuánto pesan las carpetas")));
        self.sizes_button.set_child(Some(&sizes));
        self.sizes_button.set_tooltip_text(Some(
            "Calcula el tamaño de cada carpeta de aquí, sin bloquear la ventana",
        ));
        self.on_click(&self.sizes_button, Self::measure_all_folders);

        let preview = &self.preview_box;
        preview.add_css_class("explorer-preview");
        preview.set_size_request(270, -1);
        let details = gtk::Box::new(gtk::Orientation::Vertical, 8);
        details.append(&frame);
        details.append(&self.preview_kind);
        details.append(&self.preview_title);
        details.append(&self.preview_meta);
        details.append(&grid);
        // En una ventana baja se desplaza, en vez de obligarla a crecer.
        let details = scrolled(&details, gtk::PolicyType::Never);
        details.set_vexpand(true);
        preview.append(&details);
        preview.append(&self.sizes_button);
        preview.append(&self.preview_actions);
    }

    fn build_statusbar(self: &Rc<Self>) -> gtk::Box {
        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        bar.add_css_class("explorer-statusbar");
        self.status.set_xalign(0.0);
        self.status.set_hexpand(true);
        self.status.set_ellipsize(pango::EllipsizeMode::End);
        self.free_label.set_ellipsize(pango::EllipsizeMode::End);
        self.free_label.add_css_class("explorer-free");
        self.free_bar.set_size_request(110, -1);
        self.free_bar.set_valign(gtk::Align::Center);
        self.free_bar.remove_offset_value(Some("low"));
        self.free_bar.remove_offset_value(Some("high"));
        // Cada nombre vale *hasta* su valor: rojo («full») solo a partir del 92 %.
        self.free_bar.add_offset_value("ok", 0.92);
        self.free_bar.add_offset_value("full", 1.0);
        self.prefix_button
            .set_tooltip_text(Some("Quitar el filtro (Esc)"));
        self.prefix_button.set_focus_on_click(false);
        self.on_click(&self.prefix_button, |this| {
            this.filter_prefix(String::new())
        });

        self.extract_label
            .set_ellipsize(pango::EllipsizeMode::Middle);
        self.extract_label.set_max_width_chars(36);
        let cancel = gtk::Button::with_label("Cancelar");
        cancel.set_tooltip_text(Some("Cancelar la extracción"));
        self.on_click(&cancel, Self::cancel_extractions);
        self.extract_box.append(&self.extract_spinner);
        self.extract_box.append(&self.extract_label);
        self.extract_box.append(&cancel);
        self.extract_box.set_visible(false);

        bar.append(&self.status);
        bar.append(&self.prefix_button);
        bar.append(&self.extract_box);
        bar.append(&self.free_label);
        bar.append(&self.free_bar);
        bar
    }

    fn connect_views(self: &Rc<Self>) {
        if let Some(sorter) = self
            .list_view
            .sorter()
            .and_downcast::<gtk::ColumnViewSorter>()
        {
            sorter.connect_changed(clone!(
                #[weak(rename_to = this)]
                self,
                move |sorter, _| {
                    let clicked = sorter.primary_sort_column();
                    let column = this
                        .columns
                        .iter()
                        .find(|(_, column)| Some(column) == clicked.as_ref());
                    if let (Some((sort, _)), false) = (column, this.syncing.get()) {
                        this.sort.set(*sort);
                        this.sort_desc
                            .set(sorter.primary_sort_order() == gtk::SortType::Descending);
                        this.reload();
                    }
                }
            ));
        }
        self.list_view.connect_activate(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, row| this.activate(row)
        ));
        self.icon_view.connect_activate(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, row| this.activate(row)
        ));
        self.selection.connect_selection_changed(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, _, _| this.on_selection_changed()
        ));

        // Sobre la pila: vale para la lista, los iconos y la carpeta vacía.
        let menu_click = gtk::GestureClick::new();
        menu_click.set_button(gdk::BUTTON_SECONDARY);
        menu_click.set_propagation_phase(gtk::PropagationPhase::Capture);
        menu_click.connect_pressed(clone!(
            #[weak(rename_to = this)]
            self,
            move |gesture, _, x, y| {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                // Sobre el fondo, el menú es el de la carpeta y no el de lo seleccionado.
                if this.select_under(x, y).is_none() {
                    this.selection.unselect_all();
                }
                this.popup(x, y);
            }
        ));
        self.view_stack.add_controller(menu_click);
        let empty_click = gtk::GestureClick::new();
        empty_click.connect_pressed(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, _, x, y| {
                let under = this.view_stack.pick(x, y, gtk::PickFlags::DEFAULT);
                if under.is_some_and(|under| {
                    ["listview", "gridview"].contains(&under.css_name().as_str())
                }) {
                    this.selection.unselect_all();
                }
            }
        ));
        self.view_stack.add_controller(empty_click);

        let places_click = gtk::GestureClick::new();
        places_click.set_button(gdk::BUTTON_SECONDARY);
        places_click.connect_pressed(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, _, x, y| this.places_popup(x, y)
        ));
        self.places.add_controller(places_click);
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

    /// La fila que hay en ese punto de la vista, y su widget.
    fn row_at(&self, x: f64, y: f64) -> Option<(u32, gtk::Widget)> {
        let mut widget = self.view_stack.pick(x, y, gtk::PickFlags::DEFAULT)?;
        // `row` en la lista y `child` en los iconos.
        while !["row", "child"].contains(&widget.css_name().as_str()) {
            widget = widget
                .parent()
                .filter(|parent| parent != self.view_stack.upcast_ref::<gtk::Widget>())?;
        }
        let mut cell = widget.first_child()?;
        loop {
            if let Ok(row) = cell.widget_name().parse() {
                return Some((row, widget));
            }
            cell = cell.first_child()?;
        }
    }

    /// Lo que se va a arrastrar o a abrir en el menú tiene que estar seleccionado.
    fn select_under(&self, x: f64, y: f64) -> Option<u32> {
        let (row, _) = self.row_at(x, y)?;
        if !self.selection.is_selected(row) {
            self.selection.select_item(row, true);
        }
        Some(row)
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
        self.thumbnails.borrow_mut().clear();
        let mut actions = DragAction::COPY;
        if !self.in_trash() {
            actions |= DragAction::MOVE | DragAction::LINK;
        }
        self.drag_source.set_actions(actions);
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
        self.thumbnails.borrow_mut().clear();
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
        while let Some(child) = self.crumbs.first_child() {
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
                let separator = left_label("›", "crumb-sep");
                separator.set_margin_start(2);
                separator.set_margin_end(2);
                self.crumbs.append(&separator);
            }
            let button = gtk::Button::new();
            button.set_has_frame(false);
            button.add_css_class("crumb");
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            if let Some(name) = icon_name {
                content.append(&gtk::Image::from_icon_name(name));
            }
            let text = gtk::Label::new(Some(&label));
            if index == last {
                button.add_css_class("current");
            } else if index > 0 {
                // Solo las carpetas intermedias se recortan; la raíz y la actual se leen enteras.
                text.set_ellipsize(pango::EllipsizeMode::Middle);
                text.set_width_chars(label.chars().count().min(6) as i32);
                text.set_max_width_chars(18);
            }
            content.append(&text);
            button.set_child(Some(&content));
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
            self.crumbs.append(&button);
        }
        self.show_crumbs();
    }

    // --- Lugares ------------------------------------------------------------

    fn refresh_places(self: &Rc<Self>) {
        self.places.remove_all();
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
            content.add_css_class("unmounted");
        } else if let Some(disk) = disk.clone() {
            let eject = icon_button("media-eject-symbolic", &format!("Expulsar {label}"));
            eject.add_css_class("eject");
            let label = label.to_owned();
            eject.connect_clicked(clone!(
                #[weak(rename_to = this)]
                self,
                move |_| this.use_disk(&label, disk.clone())
            ));
            content.append(&eject);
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
        content.append(&gtk::Image::from_icon_name(icon_name));
        let text = gtk::Label::new(Some(label));
        text.set_xalign(0.0);
        text.set_hexpand(true);
        text.set_ellipsize(pango::EllipsizeMode::End);
        content.append(&text);
        row.set_child(Some(&content));
        self.places.append(&row);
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
        row.set_child(Some(&left_label("Vacía", "places-empty")));
        self.places.append(&row);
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
    /// Pide el nombre de una sección; `current` es el que tiene si ya existe.
    async fn ask_section(&self, title: &str, current: &str) -> Option<String> {
        let name = self
            .prompt(title, "Nombre de la sección:", current, false)
            .await?;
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

    /// Pregunta el nombre de una sección nueva y se lo pasa a `change`.
    fn new_section(self: &Rc<Self>, change: impl FnOnce(&mut Vec<Section>, String) + 'static) {
        let this = self.clone();
        glib::spawn_future_local(async move {
            if let Some(name) = this.ask_section("Nueva sección", "").await {
                this.change_places(|all| change(all, name));
            }
        });
    }

    /// «Anclar en ▸»: las secciones donde aún no está la carpeta y crear otra.
    fn pin_submenu(self: &Rc<Self>, menu: &ContextMenu, label: &str, folder: &Path) {
        let submenu = gio::Menu::new();
        let known = gio::Menu::new();
        for section in settings::sections(&settings::load()) {
            if section.folders.iter().any(|known| known == folder) {
                continue;
            }
            let folder = folder.to_owned();
            let name = section.name.clone();
            let pin = clone!(
                #[weak(rename_to = this)]
                self,
                move || this.change_places(|all| settings::pin(all, &folder, Some(&name)))
            );
            menu.add(&known, &section.name, "", pin);
        }
        submenu.append_section(None, &known);
        let other = gio::Menu::new();
        let folder = folder.to_owned();
        let pin_in_new = clone!(
            #[weak(rename_to = this)]
            self,
            move || {
                let folder = folder.clone();
                this.new_section(move |all, name| settings::pin(all, &folder, Some(&name)));
            }
        );
        menu.add(&other, "Nueva sección…", "", pin_in_new);
        submenu.append_section(None, &other);
        menu.group.append_submenu(Some(label), &submenu);
    }

    /// Clic derecho en la barra lateral, en ese punto.
    fn places_popup(self: &Rc<Self>, x: f64, y: f64) {
        let mut menu = ContextMenu::new();
        let row = self.places.row_at_y(y as i32);
        let pinned = row
            .as_ref()
            .and_then(|row| usize::try_from(row.index()).ok())
            .is_some_and(|index| self.place_rows.borrow()[index].pinned);
        if let Some(Location::Folder(folder)) = self.place_at(row.as_ref()).filter(|_| pinned) {
            self.pin_submenu(&menu, "Mover a", &folder);
            let unpin = clone!(
                #[weak(rename_to = this)]
                self,
                move || this.change_places(|all| settings::pin(all, &folder, None))
            );
            menu.add(&menu.group, "Quitar de la barra", "", unpin);
            menu.separate();
        }
        if let Some((label, disk)) = row.as_ref().and_then(|row| self.disk_at(row)) {
            let action = match disk {
                Disk::Mount(_) | Disk::MountSystem(_) => "Montar",
                Disk::Eject(_) | Disk::EjectSystem(_) => "Expulsar",
            };
            let toggle = clone!(
                #[weak(rename_to = this)]
                self,
                move || this.use_disk(&label, disk.clone())
            );
            menu.add(&menu.group, action, "", toggle);
            menu.separate();
        }
        // Sobre un título no hay fila: es el de la primera que venga debajo.
        let section = (0..)
            .map_while(|index| self.places.row_at_index(index))
            .find(|row| {
                row.compute_bounds(&self.places)
                    .is_some_and(|area| f64::from(area.y() + area.height()) > y)
            })
            .map(|row| row.widget_name().to_string());
        let sections = settings::sections(&settings::load());
        let index = sections
            .iter()
            .position(|known| Some(&known.name) == section.as_ref());
        if let Some(index) = index {
            let Section { name, folders } = sections[index].clone();
            let old = name.clone();
            let rename = clone!(
                #[weak(rename_to = this)]
                self,
                move || this.rename_section(old.clone())
            );
            menu.add(&menu.group, &format!("Renombrar «{name}»…"), "", rename);
            if index > 0 {
                let label = format!("Quitar «{name}»");
                let remove = clone!(
                    #[weak(rename_to = this)]
                    self,
                    move || this.remove_section(name.clone(), folders.len())
                );
                menu.add(&menu.group, &label, "", remove);
            }
        }
        let create = clone!(
            #[weak(rename_to = this)]
            self,
            move || {
                this.new_section(|all, name| {
                    all.push(Section {
                        name,
                        folders: Vec::new(),
                    });
                });
            }
        );
        menu.add(&menu.group, "Nueva sección…", "", create);
        self.show_menu(menu, &self.places, x, y);
    }

    fn rename_section(self: &Rc<Self>, old: String) {
        let this = self.clone();
        glib::spawn_future_local(async move {
            if let Some(new) = this.ask_section("Renombrar sección", &old).await {
                this.change_places(|all| {
                    for section in all.iter_mut().filter(|section| section.name == old) {
                        section.name.clone_from(&new);
                    }
                });
            }
        });
    }

    /// Las secciones con carpetas ancladas preguntan antes de quitarse.
    fn remove_section(self: &Rc<Self>, name: String, pins: usize) {
        let this = self.clone();
        glib::spawn_future_local(async move {
            if pins > 0 {
                let dialog = Dialog::message(
                    &this.window,
                    &format!("¿Quitar la sección «{name}»?"),
                    &format!(
                        "Se desanclará lo que tiene ({}). Las carpetas no se borran.",
                        count(pins, "carpeta")
                    ),
                );
                dialog.set_default(&dialog.button("Cancelar", "", Answer::Cancel));
                dialog.button("Quitar", "", Answer::Accept);
                if dialog.run().await != Answer::Accept {
                    return;
                }
            }
            this.change_places(|all| all.retain(|section| section.name != name));
        });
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
        // Las filas miran `entries` en cuanto cambian los nombres: van siempre a la par.
        self.sync(|| self.names.splice(0, self.names.n_items(), &[]));
        self.entries.replace(Vec::new());
        self.path_entry.set_text(&self.path_text());
        let title = if self.in_trash() {
            "Papelera".into()
        } else {
            base_name(&self.folder())
        };
        self.window
            .set_title(Some(&format!("AidyCExplorer — {title}")));
        self.update_pathbar();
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
        self.entries.replace(entries);
        {
            let entries = self.entries.borrow();
            let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
            self.sync(|| self.names.splice(0, 0, &names));
        }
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
                Sort::Created => (
                    entry
                        .created
                        .and_then(|date| date.duration_since(UNIX_EPOCH).ok())
                        .map_or(0, |age| age.as_secs() as i64),
                    String::new(),
                ),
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
        self.empty_icon.set_icon_name(Some(icon_name));
        self.empty_title.set_text(title);
        self.empty_hint.set_text(hint);
        self.view_stack.set_visible_child_name("empty");
    }

    fn set_view_mode(self: &Rc<Self>, mode: ViewMode) {
        self.view_mode.set(mode);
        self.attach_model();
        self.sync_view_page();
        self.sync(|| {
            self.list_mode_button.set_active(mode == ViewMode::List);
            self.icons_mode_button.set_active(mode == ViewMode::Icons);
        });
        // La selección es común a las dos vistas; solo falta llevarla a la vista.
        self.select_paths(&self.selected_paths());
        self.focus_view();
        self.save_settings();
    }

    /// Solo la vista visible tiene filas: así no se leen miniaturas que nadie ve.
    fn attach_model(&self) {
        let list = self.view_mode.get() == ViewMode::List;
        self.list_view.set_model(list.then_some(&self.selection));
        self.icon_view.set_model((!list).then_some(&self.selection));
    }

    fn focus_view(&self) {
        match self.view_mode.get() {
            ViewMode::List => self.list_view.grab_focus(),
            ViewMode::Icons => self.icon_view.grab_focus(),
        };
    }

    // --- Selección ----------------------------------------------------------

    fn selected(&self) -> Vec<DirEntry> {
        let rows = self.selection.selection();
        let entries = self.entries.borrow();
        (0..rows.size())
            .filter_map(|index| entries.get(rows.nth(index as u32) as usize).cloned())
            .collect()
    }

    fn select_paths(&self, targets: &[PathBuf]) {
        let rows: Vec<u32> = self
            .entries
            .borrow()
            .iter()
            .enumerate()
            .filter(|(_, entry)| targets.contains(&entry.path))
            .map(|(index, _)| index as u32)
            .collect();
        self.sync(|| {
            self.selection.unselect_all();
            for row in &rows {
                self.selection.select_item(*row, false);
            }
            if let Some(first) = rows.first() {
                // También el foco, para que las flechas sigan desde ahí.
                let flags = gtk::ListScrollFlags::FOCUS;
                match self.view_mode.get() {
                    ViewMode::List => self.list_view.scroll_to(*first, None, flags, None),
                    ViewMode::Icons => self.icon_view.scroll_to(*first, flags, None),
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
        let Some(row) = entries.iter().position(|entry| entry.path == path) else {
            return;
        };
        // Al desplazar la lista, la etiqueta pudo pasar a otra fila.
        if let Some(label) = self
            .size_labels
            .borrow()
            .get(&(row as u32))
            .filter(|label| label.widget_name() == row.to_string())
        {
            label.set_text(&self.size_text(&entries[row]));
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
        set_icon(&self.preview_image, name, PREVIEW_ICON);
    }

    fn update_preview(&self) {
        let rows = self.selected();
        self.preview_actions.set_visible(rows.len() == 1);
        self.preview_meta.set_visible(false);
        self.sizes_button.set_visible(false);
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
            Some(image) => {
                self.preview_image.set_pixel_size(PREVIEW_MAX);
                self.preview_image.set_paintable(Some(&image));
            }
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

    fn activate(self: &Rc<Self>, row: u32) {
        let entry = self.entries.borrow().get(row as usize).cloned();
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
        let (this, entry) = (self.clone(), entry.clone());
        glib::spawn_future_local(async move {
            let dialog = Dialog::message(
                &this.window,
                &format!("¿Extraer «{}»?", entry.name),
                "Se extraerá en esta misma carpeta, sin reemplazar nada.",
            );
            dialog.button("Cancelar", "", Answer::Cancel);
            dialog.button("Abrir con…", "", Answer::Other);
            let extract = dialog.button("Extraer aquí", "suggested-action", Answer::Accept);
            dialog.set_default(&extract);
            match dialog.run().await {
                Answer::Accept => this.queue_extractions(vec![entry.path], this.folder()),
                Answer::Other => this.open_with_selected(),
                _ => {}
            }
        });
    }

    fn extract_here(self: &Rc<Self>) {
        self.queue_extractions(self.selected_paths(), self.folder());
    }

    fn extract_to(self: &Rc<Self>) {
        let (this, paths) = (self.clone(), self.selected_paths());
        glib::spawn_future_local(async move {
            let dialog = gtk::FileDialog::new();
            dialog.set_title("Extraer en…");
            dialog.set_accept_label(Some("Extraer"));
            dialog.set_initial_folder(Some(&gio::File::for_path(this.folder())));
            let chosen = dialog.select_folder_future(Some(&this.window)).await;
            if let Some(dest) = chosen.ok().and_then(|folder| folder.path()) {
                this.queue_extractions(paths, dest);
            }
        });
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
                        glib::spawn_future_local(async move {
                            explorer.on_extracted(result).await;
                        });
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

    async fn on_extracted(self: &Rc<Self>, result: Result<PathBuf, archives::Error>) {
        let job = self
            .extraction
            .borrow()
            .as_ref()
            .map(|job| (job.archive.clone(), job.dest.clone()));
        let Some((archive, dest)) = job else {
            return; // la ventana se cerró
        };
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
                let password = self
                    .prompt("Archivo con contraseña", &label, "", true)
                    .await;
                if let Some(password) = password.filter(|password| !password.is_empty()) {
                    self.extract_queue
                        .borrow_mut()
                        .push_front((archive, dest, Some(password)));
                }
            }
            Err(archives::Error::Failed(error)) => {
                self.error_dialog(&format!("{name}\n\n{error}")).run().await;
            }
        }
        // Al cerrar la ventana con el diálogo abierto ya no hay nada que seguir.
        if self.extraction.borrow().is_some() {
            // Hasta aquí sigue puesta: lo que se pida con un diálogo abierto espera su turno.
            self.next_extraction();
        }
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

        let this = self.clone();
        let entry = entry.clone();
        glib::spawn_future_local(async move {
            let chosen = this
                .choose_app(&entry, archive, &apps, suggested, current)
                .await;
            if let Some((index, always)) = chosen {
                this.open_in(
                    &entry,
                    apps[index].as_ref(),
                    always.then_some(content),
                    ours,
                );
            }
        });
    }

    /// Devuelve la fila elegida y si hay que usarla siempre.
    async fn choose_app(
        &self,
        entry: &DirEntry,
        archive: bool,
        apps: &[Option<gio::AppInfo>],
        suggested: usize,
        current: Option<usize>,
    ) -> Option<(usize, bool)> {
        let dialog = self.form_dialog("Abrir con…", "Abrir");
        dialog.window.set_default_size(420, 460);
        let label = left_label(&format!("Abrir «{}» con:", entry.name), "dialog-text");
        label.set_ellipsize(pango::EllipsizeMode::Middle);
        dialog.area.append(&label);
        let search = gtk::SearchEntry::new();
        search.set_placeholder_text(Some("Buscar un programa"));
        dialog.area.append(&search);

        let own_name = if archive {
            "Extraer con AidyCExplorer"
        } else {
            "Reproductor de AidyCExplorer"
        };
        let list = gtk::ListBox::new();
        list.set_activate_on_single_click(false);
        let mut names = Vec::new();
        for app in apps {
            let name = app.as_ref().map_or_else(|| own_name.into(), app_label);
            let image = match app.as_ref().and_then(|app| app.icon()) {
                Some(icon) => gtk::Image::from_gicon(&icon),
                None if app.is_none() => logo(LIST_ICON),
                None => gtk::Image::from_icon_name("application-x-executable"),
            };
            image.set_pixel_size(LIST_ICON);
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            content.append(&image);
            content.append(&left_label(&name, "app-name"));
            list.append(&content);
            names.push(name.to_lowercase());
        }
        list.set_header_func(move |row, before| {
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
            row.set_header(Some(&left_label(title, "places-header")));
        });
        let matches = Rc::new(clone!(
            #[weak]
            search,
            #[upgrade_or]
            true,
            move |row: &gtk::ListBoxRow| {
                names[row.index() as usize].contains(search.text().trim().to_lowercase().as_str())
            }
        ));
        list.set_filter_func({
            let matches = matches.clone();
            move |row| matches(row)
        });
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
        let accept = dialog.window.default_widget();
        let accept = move || {
            if let Some(button) = &accept {
                button.activate();
            }
        };
        search.connect_activate(clone!(
            #[strong]
            accept,
            move |_| accept()
        ));
        list.connect_row_activated(move |_, _| accept());
        list.select_row(list.row_at_index(current.unwrap_or(0) as i32).as_ref());
        let scroll = scrolled(&list, gtk::PolicyType::Never);
        scroll.set_vexpand(true);
        dialog.area.append(&scroll);
        let remember = gtk::CheckButton::with_label("Usar siempre para este tipo de archivo");
        dialog.area.append(&remember);
        search.grab_focus();

        let answer = dialog.run().await;
        list.selected_row()
            .filter(|_| answer == Answer::Accept)
            .map(|row| (row.index() as usize, remember.is_active()))
    }

    /// Abre con `app`, o con el propio explorador si es `None`. Con `always` la deja puesta
    /// para ese tipo; `ours` dice si el explorador también sabe abrirlo.
    fn open_in(
        self: &Rc<Self>,
        entry: &DirEntry,
        app: Option<&gio::AppInfo>,
        always: Option<String>,
        ours: bool,
    ) {
        if let Some(content) = always {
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
            if self.is_archive(entry) {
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
        let text = uris.join("\n");
        let verb = if cut { "cut" } else { "copy" };
        let bytes = |kind: &str, content: String| {
            gdk::ContentProvider::for_bytes(kind, &glib::Bytes::from_owned(content.into_bytes()))
        };
        let content = gdk::ContentProvider::new_union(&[
            bytes("text/uri-list", uris.join("\r\n") + "\r\n"),
            bytes("x-special/gnome-copied-files", format!("{verb}\n{text}")),
            gdk::ContentProvider::for_value(&text.to_value()),
        ]);
        let owned = display().clipboard().set_content(Some(&content)).is_ok();
        self.status.set_text(&if owned {
            format!(
                "{} al portapapeles",
                count(uris.len(), if cut { "cortado" } else { "copiado" })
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
        display().clipboard().set_text(&text.join("\n"));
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
        let folder = self.folder();
        if display().clipboard().is_local() {
            let (paths, cut) = self.clipboard.borrow().clone();
            if cut {
                self.clipboard.take();
            }
            self.paste_into(&folder, &paths, cut);
            return;
        }
        // Lo último lo copió otra app, u otra ventana: lo de aquí ya no vale.
        self.clipboard.take();
        let this = self.clone();
        glib::spawn_future_local(async move {
            match copied_elsewhere().await {
                Ok((paths, cut)) => this.paste_into(&folder, &paths, cut),
                Err(error) => this.error(&format!("No se pudo leer el portapapeles: {error}")),
            }
        });
    }

    fn paste_into(self: &Rc<Self>, folder: &Path, paths: &[PathBuf], cut: bool) {
        if paths.is_empty() {
            self.status.set_text("No hay archivos en el portapapeles");
            return;
        }
        let operation = if cut { fs::move_entry } else { fs::copy_entry };
        self.for_each(paths, |path| operation(path, folder));
    }

    fn can_paste(&self) -> bool {
        let clipboard = display().clipboard();
        if clipboard.is_local() {
            return !self.clipboard.borrow().0.is_empty();
        }
        let formats = clipboard.formats();
        COPIED_FILES
            .iter()
            .any(|kind| formats.contain_mime_type(kind))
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
        let (this, entry) = (self.clone(), entry.clone());
        glib::spawn_future_local(async move {
            let name = this
                .prompt("Renombrar", "Nombre nuevo", &entry.name, false)
                .await;
            if let Some(name) = name.filter(|name| *name != entry.name) {
                this.finish_naming(fs::rename_entry(&entry.path, &name));
            }
        });
    }

    fn new_folder(self: &Rc<Self>) {
        if self.in_trash() {
            self.error("No se pueden crear carpetas en la papelera");
            return;
        }
        let this = self.clone();
        glib::spawn_future_local(async move {
            let name = this
                .prompt(
                    "Nueva carpeta",
                    "Nombre de la carpeta",
                    "Carpeta nueva",
                    false,
                )
                .await;
            if let Some(name) = name {
                this.finish_naming(fs::make_directory(&this.folder(), &name));
            }
        });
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
        let dialog = Dialog::message(
            &self.window,
            &format!("¿Eliminar {} para siempre?", count(rows.len(), "elemento")),
            &format!(
                "{}{more}\n\nNo se podrá recuperar desde la papelera.",
                names.join(", ")
            ),
        );
        dialog.set_default(&dialog.button("Cancelar", "", Answer::Cancel));
        dialog.button("Eliminar", "destructive-action", Answer::Accept);
        let operation = if self.in_trash() {
            fs::delete_trash_item
        } else {
            fs::delete_path
        };
        let this = self.clone();
        glib::spawn_future_local(async move {
            if dialog.run().await == Answer::Accept {
                let paths: Vec<PathBuf> = rows.into_iter().map(|entry| entry.path).collect();
                this.for_each(&paths, operation);
            }
        });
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
        let detail = format!(
            "Tipo: {kind}\nTamaño: {size}\nRuta: {}{origin}",
            entry.path.display()
        );
        let dialog = Dialog::message(&self.window, &entry.name, &detail);
        if entry.is_dir && !self.in_trash() {
            dialog.button("Cambiar icono…", "", Answer::Other);
        }
        dialog.set_default(&dialog.button("Cerrar", "", Answer::Cancel));
        let (this, entry) = (self.clone(), entry.clone());
        glib::spawn_future_local(async move {
            if dialog.run().await == Answer::Other {
                this.change_folder_icon(&entry).await;
            }
        });
    }

    // --- Icono de una carpeta -----------------------------------------------

    async fn change_folder_icon(self: &Rc<Self>, entry: &DirEntry) {
        // Solo carpetas que el tema tenga en grande: las demás se verían diminutas.
        let theme = icon_theme();
        let mut icons: Vec<glib::GString> = theme.icon_names();
        icons.retain(|name| {
            // -1 es un icono vectorial.
            let large = |size: &i32| *size == -1 || *size >= ICON_VIEW_SIZE / 2;
            name.starts_with("folder")
                && !name.ends_with("-symbolic")
                && theme.icon_sizes(name).iter().any(large)
        });
        icons.sort();
        icons.dedup();

        let dialog = self.form_dialog("Icono de la carpeta", "Aceptar");
        dialog.window.set_default_size(620, 460);
        if entry.icon.is_some() {
            let reset = dialog.button("Quitar icono", "", Answer::Reset);
            dialog
                .buttons
                .reorder_child_after(&reset, gtk::Widget::NONE);
        }
        let image = dialog.button("Elegir una imagen…", "", Answer::Other);
        dialog
            .buttons
            .reorder_child_after(&image, gtk::Widget::NONE);
        let label = left_label(&format!("Icono para «{}»:", entry.name), "dialog-text");
        dialog.area.append(&label);

        let names: Vec<&str> = icons.iter().map(|name| name.as_str()).collect();
        let selection = gtk::SingleSelection::new(Some(gtk::StringList::new(&names)));
        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(|_, item| {
            if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
                item.set_child(Some(&icon_cell()));
            }
        });
        factory.connect_bind(|_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let name = item.item().and_downcast::<gtk::StringObject>();
            if let (Some(name), Some(cell)) = (name, item.child()) {
                if let (Some(image), Some(label)) = cell_parts(&cell) {
                    let name = name.string();
                    set_icon(&image, &name, ICON_VIEW_SIZE);
                    let short = name.trim_start_matches("folder").trim_matches(['-', '_']);
                    label.set_text(if short.is_empty() { "normal" } else { short });
                }
            }
        });
        let grid = gtk::GridView::new(Some(selection.clone()), Some(factory));
        grid.set_max_columns(40);
        let accept = dialog.window.default_widget();
        grid.connect_activate(move |_, _| {
            if let Some(button) = &accept {
                button.activate();
            }
        });
        let scroll = scrolled(&grid, gtk::PolicyType::Never);
        scroll.set_vexpand(true);
        dialog.area.append(&scroll);
        let current = entry.icon.as_deref().unwrap_or("folder");
        if let Some(index) = names.iter().position(|name| *name == current) {
            grid.scroll_to(index as u32, gtk::ListScrollFlags::SELECT, None);
        }

        let icon = match dialog.run().await {
            Answer::Accept => match names.get(selection.selected() as usize) {
                Some(name) => Some(name.to_string()).filter(|name| name != "folder"),
                None => return,
            },
            Answer::Other => match self.choose_image().await {
                Some(path) => Some(path),
                None => return,
            },
            Answer::Reset => None,
            Answer::Cancel => return,
        };
        self.finish_naming(
            fs::set_folder_icon(&entry.path, icon.as_deref()).map(|()| entry.path.clone()),
        );
    }

    async fn choose_image(&self) -> Option<String> {
        let filter = gtk::FileFilter::new();
        filter.set_name(Some("Imágenes"));
        filter.add_mime_type("image/*");
        let dialog = gtk::FileDialog::new();
        dialog.set_title("Elegir una imagen");
        dialog.set_accept_label(Some("Elegir"));
        dialog.set_default_filter(Some(&filter));
        let folder =
            glib::user_special_dir(glib::UserDirectory::Pictures).unwrap_or_else(glib::home_dir);
        dialog.set_initial_folder(Some(&gio::File::for_path(folder)));
        let path = dialog.open_future(Some(&self.window)).await.ok()?.path()?;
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
        // Antes que la vista, para que arrastrar un archivo no empiece a seleccionar.
        self.drag_source
            .set_propagation_phase(gtk::PropagationPhase::Capture);
        self.drag_source.connect_prepare(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            None,
            move |source, x, y| {
                this.select_under(x, y)?;
                let selected = this.selected();
                let icon = match selected.as_slice() {
                    [entry] => fs::icon_name(entry),
                    _ => "edit-copy",
                };
                let icon = icon_theme().lookup_icon(
                    icon,
                    &["text-x-generic"],
                    32,
                    source.widget().map_or(1, |view| view.scale_factor()),
                    gtk::TextDirection::None,
                    gtk::IconLookupFlags::empty(),
                );
                source.set_icon(Some(&icon), 0, 0);
                let files: Vec<gio::File> = selected
                    .iter()
                    .map(|entry| gio::File::for_path(&entry.path))
                    .collect();
                let files = gdk::FileList::from_array(&files).to_value();
                Some(gdk::ContentProvider::for_value(&files))
            }
        ));
        self.drag_source.connect_drag_end(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, drag, _| {
                if drag.selected_action() == DragAction::MOVE {
                    this.files_changed();
                }
            }
        ));
        self.view_stack.add_controller(self.drag_source.clone());

        let actions = DragAction::COPY | DragAction::MOVE;
        let drop = gtk::DropTarget::new(gdk::FileList::static_type(), actions);
        drop.connect_motion(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            NO_ACTION,
            move |drop, x, y| {
                let row = this.folder_row_at(x, y);
                let action = this.view_drop_action(drop, row.as_ref().map(|(row, _)| *row));
                this.highlight(
                    row.filter(|_| action != NO_ACTION)
                        .map(|(_, widget)| widget),
                );
                action
            }
        ));
        drop.connect_leave(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.highlight(None)
        ));
        drop.connect_drop(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            false,
            move |drop, files, x, y| {
                this.highlight(None);
                let row = this.folder_row_at(x, y).map(|(row, _)| row);
                let action = this.view_drop_action(drop, row);
                this.receive(files, this.drop_destination(row), action)
            }
        ));
        self.view_stack.add_controller(drop);

        let drop = gtk::DropTarget::new(gdk::FileList::static_type(), actions);
        let place_action =
            |this: &Self, drop: &gtk::DropTarget, row: Option<&gtk::ListBoxRow>| match (
                this.place_at(row),
                drop.current_drop(),
            ) {
                (Some(target), Some(drop)) => this.drop_action(&drop, target == Location::Trash),
                _ => NO_ACTION,
            };
        drop.connect_motion(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            NO_ACTION,
            move |drop, _, y| {
                let row = this.places.row_at_y(y as i32);
                let action = place_action(&this, drop, row.as_ref());
                match row.filter(|_| action != NO_ACTION) {
                    Some(row) => this.places.drag_highlight_row(&row),
                    None => this.places.drag_unhighlight_row(),
                }
                action
            }
        ));
        drop.connect_leave(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.places.drag_unhighlight_row()
        ));
        drop.connect_drop(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            false,
            move |drop, files, _, y| {
                this.places.drag_unhighlight_row();
                let row = this.places.row_at_y(y as i32);
                let action = place_action(&this, drop, row.as_ref());
                this.receive(files, this.place_at(row.as_ref()), action)
            }
        ));
        self.places.add_controller(drop);
    }

    fn folder_row_at(&self, x: f64, y: f64) -> Option<(u32, gtk::Widget)> {
        self.row_at(x, y).filter(|(row, _)| {
            self.entries
                .borrow()
                .get(*row as usize)
                .is_some_and(|entry| entry.is_dir)
        })
    }

    /// Marca la carpeta en la que caería lo que se arrastra.
    fn highlight(&self, row: Option<gtk::Widget>) {
        if *self.drop_row.borrow() == row {
            return;
        }
        if let Some(row) = &row {
            row.add_css_class("drop-here");
        }
        if let Some(before) = self.drop_row.replace(row) {
            before.remove_css_class("drop-here");
        }
    }

    /// La carpeta bajo el puntero o, si no hay, la que se está viendo.
    fn drop_destination(&self, row: Option<u32>) -> Option<Location> {
        if self.in_trash() {
            return None;
        }
        let entries = self.entries.borrow();
        let folder = row
            .and_then(|row| entries.get(row as usize))
            .map(|entry| Location::Folder(entry.path.clone()));
        Some(folder.unwrap_or_else(|| self.location()))
    }

    fn view_drop_action(&self, target: &gtk::DropTarget, folder: Option<u32>) -> DragAction {
        let Some(drop) = target.current_drop().filter(|_| !self.in_trash()) else {
            return NO_ACTION;
        };
        // Lo que se arrastra ya está aquí, y no cabe dentro de sí mismo.
        if drop.drag().is_some() && folder.is_none_or(|row| self.selection.is_selected(row)) {
            return NO_ACTION;
        }
        self.drop_action(&drop, false)
    }

    fn drop_action(&self, drop: &gdk::Drop, move_only: bool) -> DragAction {
        let offered = drop.actions();
        if move_only {
            return offered & DragAction::MOVE;
        }
        // Entre carpetas nuestras se mueve; lo que llega de otra app se copia.
        let wanted = if drop.drag().is_some() && !self.ctrl_held(drop) {
            DragAction::MOVE
        } else {
            DragAction::COPY
        };
        [wanted, DragAction::COPY, DragAction::MOVE]
            .into_iter()
            .find(|action| offered.intersects(*action))
            .unwrap_or(NO_ACTION)
    }

    fn ctrl_held(&self, drop: &gdk::Drop) -> bool {
        self.window
            .surface()
            .and_then(|surface| surface.device_position(&drop.device()))
            .is_some_and(|(_, _, state)| state.contains(ModifierType::CONTROL_MASK))
    }

    /// Falso si no hay nada que hacer con lo soltado.
    fn receive(
        self: &Rc<Self>,
        files: &glib::Value,
        target: Option<Location>,
        action: DragAction,
    ) -> bool {
        let Ok(files) = files.get::<gdk::FileList>() else {
            return false;
        };
        let uris: Vec<glib::GString> = files.files().iter().map(|file| file.uri()).collect();
        let paths = fs::paths_from_uris(&uris);
        let Some(target) = target.filter(|_| action != NO_ACTION && !paths.is_empty()) else {
            return false;
        };
        self.transfer_later(paths, target, action == DragAction::MOVE);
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

    /// Clic derecho en la vista, en ese punto.
    fn popup(self: &Rc<Self>, x: f64, y: f64) {
        let rows = self.selected();
        let trash = self.in_trash();
        // Texto, acción y tecla; cada grupo va separado.
        type Item = (&'static str, Action, &'static str);
        let mut groups: Vec<Vec<Item>> = Vec::new();
        if let Some(first) = rows.first() {
            let single = rows.len() == 1;
            let open = if single && self.plays_here(first) {
                "Reproducir"
            } else {
                "Abrir"
            };
            let mut group: Vec<Item> = vec![(open, Self::open_selected, "Return")];
            if single && !first.is_dir {
                group.push(("Abrir con…", Self::open_with_selected, ""));
            }
            if single && first.is_dir && !trash {
                group.push(("Abrir en terminal", Self::open_terminal, ""));
            }
            groups.push(group);
            if single && !first.is_dir && !trash && fs::is_wallpaper(&first.path) {
                groups.push(vec![(
                    "Poner como fondo de pantalla",
                    Self::set_wallpaper,
                    "",
                )]);
            }
        }
        if !rows.is_empty() && rows.iter().all(|row| self.is_archive(row)) {
            groups.push(vec![
                ("Extraer aquí", Self::extract_here, ""),
                ("Extraer en…", Self::extract_to, ""),
            ]);
        }
        if trash {
            if !rows.is_empty() {
                groups.push(vec![("Restaurar", Self::restore_selected, "")]);
            }
        } else {
            let mut edit: Vec<Item> = Vec::new();
            if !rows.is_empty() {
                edit.push(("Copiar", Self::copy, "<Control>c"));
                edit.push(("Cortar", Self::cut, "<Control>x"));
                edit.push(("Copiar ruta", Self::copy_path, ""));
            }
            if self.can_paste() {
                edit.push(("Pegar", Self::paste, "<Control>v"));
            }
            if rows.len() == 1 {
                edit.push(("Renombrar…", Self::rename, "F2"));
            }
            if !edit.is_empty() {
                groups.push(edit);
            }
            groups.push(vec![(
                "Nueva carpeta…",
                Self::new_folder,
                "<Control><Shift>n",
            )]);
        }
        const DELETE: &str = "Eliminar definitivamente…";
        if rows.is_empty() {
            let mut tail: Vec<Item> = Vec::new();
            if !trash && !self.folders().is_empty() {
                tail.push((
                    "Calcular tamaño de las carpetas",
                    Self::measure_all_folders,
                    "",
                ));
            }
            tail.push(("Actualizar", Self::refresh, "F5"));
            groups.push(tail);
        } else {
            let mut danger: Vec<Item> = Vec::new();
            if !trash {
                danger.push(("Mover a la papelera", Self::trash_selected, "Delete"));
            }
            danger.push((DELETE, Self::delete_selected, "<Shift>Delete"));
            groups.push(danger);
            if rows.len() == 1 {
                groups.push(vec![("Propiedades", Self::properties, "")]);
            }
        }

        let mut menu = ContextMenu::new();
        for (index, group) in groups.into_iter().enumerate() {
            if index > 0 {
                menu.separate();
            }
            for (label, action, accel) in group {
                let action = clone!(
                    #[weak(rename_to = this)]
                    self,
                    move || action(&this)
                );
                if label == DELETE {
                    menu.add_danger(label, accel, action);
                } else {
                    menu.add(&menu.group, label, accel, action);
                }
            }
            if let (0, [entry], false) = (index, rows.as_slice(), trash) {
                if entry.is_dir {
                    self.pin_submenu(&menu, "Anclar en", &entry.path);
                }
            }
        }
        if rows.is_empty() {
            self.sort_submenu(&menu);
        }
        self.show_menu(menu, &self.view_stack, x, y);
    }

    /// «Ordenar por ▸», con el orden actual marcado.
    fn sort_submenu(self: &Rc<Self>, menu: &ContextMenu) {
        let current = SORT_MENU
            .iter()
            .flatten()
            .position(|(_, sort, desc)| (*sort, *desc) == (self.sort.get(), self.sort_desc.get()))
            .map_or(-1, |index| index as i32);
        let entry = gio::SimpleAction::new_stateful(
            "sort",
            Some(glib::VariantTy::INT32),
            &current.to_variant(),
        );
        entry.connect_activate(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, chosen| {
                let chosen = chosen.and_then(|index| index.get::<i32>());
                let Some((_, sort, desc)) =
                    chosen.and_then(|index| SORT_MENU.as_flattened().get(index as usize))
                else {
                    return;
                };
                this.sort.set(*sort);
                this.sort_desc.set(*desc);
                this.sync(|| this.mark_sort());
                this.reload();
            }
        ));
        menu.actions.add_action(&entry);
        let submenu = gio::Menu::new();
        let mut index = 0;
        for pair in SORT_MENU {
            let group = gio::Menu::new();
            for (label, ..) in pair {
                group.append(Some(label), Some(&format!("menu.sort({index})")));
                index += 1;
            }
            submenu.append_section(None, &group);
        }
        menu.group.append_submenu(Some("Ordenar por"), &submenu);
    }

    fn show_menu(&self, menu: ContextMenu, widget: &impl IsA<gtk::Widget>, x: f64, y: f64) {
        if let Some(root) = self.window.child() {
            menu.popup(&root, widget, x, y);
        }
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
    fn type_prefix(self: &Rc<Self>, key: Key, state: ModifierType) -> Propagation {
        let shortcuts =
            ModifierType::CONTROL_MASK | ModifierType::ALT_MASK | ModifierType::SUPER_MASK;
        let Some(char) = key.to_unicode().filter(|char| !char.is_control()) else {
            return Propagation::Proceed;
        };
        let mut prefix = self.prefix.borrow().clone();
        if self.prefix_time.get().elapsed() >= TYPING_PAUSE {
            prefix.clear();
        }
        // Un espacio suelto no filtra: pulsa el botón que tenga el foco.
        if state.intersects(shortcuts) || (prefix.is_empty() && char.is_whitespace()) {
            return Propagation::Proceed;
        }
        prefix.push(char);
        self.filter_prefix(prefix);
        Propagation::Stop
    }

    fn on_key(self: &Rc<Self>, key: Key, state: ModifierType) -> Propagation {
        if popover_has_focus(&self.window) {
            return Propagation::Proceed;
        }
        let name = key.name().unwrap_or_default().to_lowercase();
        let ctrl = state.contains(ModifierType::CONTROL_MASK);
        let alt = state.contains(ModifierType::ALT_MASK);
        let shift = state.contains(ModifierType::SHIFT_MASK);
        let searching = has_focus_inside(&self.search);
        if searching || has_focus_inside(&self.path_entry) {
            if name != "escape" {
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
        match name.as_str() {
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
            "f" if ctrl => {
                self.search.grab_focus();
            }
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
            _ => return self.type_prefix(key, state),
        }
        Propagation::Stop
    }

    // --- Diálogos -----------------------------------------------------------
    // --- Diálogos -----------------------------------------------------------

    fn form_dialog(&self, title: &str, accept: &str) -> Dialog {
        let dialog = Dialog::new(&self.window, title);
        dialog.button("Cancelar", "", Answer::Cancel);
        dialog.set_default(&dialog.button(accept, "suggested-action", Answer::Accept));
        dialog
    }

    async fn prompt(&self, title: &str, label: &str, text: &str, secret: bool) -> Option<String> {
        let dialog = self.form_dialog(title, "Aceptar");
        dialog.window.set_default_size(380, -1);
        dialog.area.append(&left_label(label, "dialog-text"));
        let entry = gtk::Entry::new();
        entry.set_text(text);
        entry.set_activates_default(true);
        entry.set_visibility(!secret);
        dialog.area.append(&entry);
        entry.grab_focus();
        // Al renombrar se selecciona el nombre sin la extensión.
        let stem = Path::new(text)
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy();
        entry.select_region(0, stem.chars().count() as i32);
        let answer = dialog.run().await;
        (answer == Answer::Accept).then(|| entry.text().into())
    }

    fn error_dialog(&self, text: &str) -> Dialog {
        let dialog = Dialog::message(&self.window, text, "");
        dialog.set_default(&dialog.button("Cerrar", "", Answer::Cancel));
        dialog
    }

    fn error(&self, text: &str) {
        let dialog = self.error_dialog(text);
        glib::spawn_future_local(async move {
            dialog.run().await;
        });
    }
}
