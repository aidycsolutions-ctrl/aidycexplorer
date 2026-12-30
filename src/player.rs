//! Reproductor integrado de audio y vídeo (playbin de GStreamer).

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gst::prelude::*;
use gstreamer as gst;
use gtk::gdk::{self, Key};
use gtk::glib::{self, clone, ControlFlow, Propagation};
use gtk::prelude::*;

use crate::fs::{format_clock, media_kind, media_playlist, uri_of, Media};
use crate::ui::{icon_button, popover_has_focus, Answer, Dialog};

const SEEK_STEP: f64 = 5.0;

thread_local! {
    static PLAYER: RefCell<Option<Rc<Player>>> = const { RefCell::new(None) };
}

type Action = fn(&Rc<Player>);

struct Player {
    window: gtk::Window,
    playbin: gst::Element,
    watch: RefCell<Option<gst::bus::BusWatchGuard>>,
    timer: RefCell<Option<glib::SourceId>>,
    stage: gtk::Stack,
    cover: gtk::Image,
    audio_title: gtk::Label,
    controls: gtk::Box,
    play_button: gtk::Button,
    prev_button: gtk::Button,
    next_button: gtk::Button,
    full_button: gtk::Button,
    seek: gtk::Scale,
    time_label: gtk::Label,
    volume: gtk::ScaleButton,
    playlist: RefCell<Vec<PathBuf>>,
    index: Cell<usize>,
    duration: Cell<Option<f64>>,
    playing: Cell<bool>,
    fullscreen: Cell<bool>,
    volume_pending: Cell<bool>,
}

/// Reproduce `path`, en la ventana ya abierta si la hay. Falso si aquí no se puede
/// (falta GStreamer) y hay que usar la aplicación del sistema.
pub fn play(path: &Path, show_hidden: bool) -> bool {
    let player = match PLAYER.with_borrow(Clone::clone) {
        Some(player) => player,
        None => {
            let Some(player) = Player::new() else {
                return false;
            };
            PLAYER.set(Some(player.clone()));
            player
        }
    };
    let (playlist, index) = media_playlist(path, show_hidden);
    player.playlist.replace(playlist);
    player.index.set(index);
    player.load();
    player.window.present();
    true
}

pub fn window() -> Option<gtk::Window> {
    PLAYER.with_borrow(|player| player.as_ref().map(|player| player.window.clone()))
}

impl Player {
    fn new() -> Option<Rc<Self>> {
        gst::init().ok()?;
        let playbin = gst::ElementFactory::make("playbin").build().ok()?;

        let window = gtk::Window::new();
        window.set_default_size(820, 520);
        window.add_css_class("aidycexplorer");

        // El vídeo, o la carátula o una nota si es audio.
        let stage = gtk::Stack::new();
        stage.set_vexpand(true);
        let mut video_area = None;
        if let Ok(sink) = gst::ElementFactory::make("gtk4paintablesink").build() {
            let picture =
                gtk::Picture::for_paintable(&sink.property::<gdk::Paintable>("paintable"));
            playbin.set_property("video-sink", &sink);
            stage.add_named(&picture, Some("video"));
            video_area = Some(picture);
        }
        let cover = gtk::Image::new();
        let audio_title = gtk::Label::new(None);
        audio_title.set_wrap(true);
        audio_title.set_justify(gtk::Justification::Center);
        let audio_box = gtk::Box::new(gtk::Orientation::Vertical, 16);
        audio_box.set_valign(gtk::Align::Center);
        audio_box.append(&cover);
        audio_box.append(&audio_title);
        stage.add_named(&audio_box, Some("audio"));

        let seek = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 1.0);
        seek.set_draw_value(false);
        seek.set_hexpand(true);
        let volume = gtk::ScaleButton::new(
            0.0,
            1.0,
            0.02,
            &[
                "audio-volume-muted-symbolic",
                "audio-volume-high-symbolic",
                "audio-volume-low-symbolic",
                "audio-volume-medium-symbolic",
            ],
        );
        volume.set_tooltip_text(Some("Volumen"));
        volume.set_value(1.0);

        let player = Rc::new(Self {
            window,
            playbin,
            watch: RefCell::default(),
            timer: RefCell::default(),
            stage,
            cover,
            audio_title,
            controls: gtk::Box::new(gtk::Orientation::Horizontal, 6),
            play_button: icon_button("media-playback-pause-symbolic", "Pausa (Espacio)"),
            prev_button: icon_button("media-skip-backward-symbolic", "Anterior (P)"),
            next_button: icon_button("media-skip-forward-symbolic", "Siguiente (N)"),
            full_button: icon_button("view-fullscreen-symbolic", "Pantalla completa (F)"),
            seek,
            time_label: gtk::Label::new(Some("0:00 / --:--")),
            volume,
            playlist: RefCell::default(),
            index: Cell::new(0),
            duration: Cell::new(None),
            playing: Cell::new(false),
            fullscreen: Cell::new(false),
            volume_pending: Cell::new(false),
        });
        player.build(video_area);
        Some(player)
    }

    fn build(self: &Rc<Self>, video_area: Option<gtk::Picture>) {
        self.controls.add_css_class("explorer-toolbar");
        for button in [&self.prev_button, &self.play_button, &self.next_button] {
            self.controls.append(button);
        }
        self.controls.append(&self.seek);
        self.controls.append(&self.time_label);
        self.controls.append(&self.volume);
        self.controls.append(&self.full_button);
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.append(&self.stage);
        root.append(&self.controls);
        self.window.set_child(Some(&root));

        let actions: [(&gtk::Button, Action); 4] = [
            (&self.play_button, Self::toggle),
            (&self.prev_button, Self::previous),
            (&self.next_button, Self::next),
            (&self.full_button, |this| this.toggle_fullscreen()),
        ];
        for (button, action) in actions {
            button.connect_clicked(clone!(
                #[weak(rename_to = this)]
                self,
                move |_| action(&this)
            ));
        }
        self.seek.connect_change_value(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            Propagation::Proceed,
            move |_, _, value| {
                this.seek_to(value);
                Propagation::Proceed
            }
        ));
        self.volume.connect_value_changed(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, _| this.apply_volume()
        ));
        if let Some(area) = video_area {
            let click = gtk::GestureClick::new();
            click.connect_pressed(clone!(
                #[weak(rename_to = this)]
                self,
                move |_, presses, _, _| {
                    // El segundo clic deshace la pausa del primero.
                    this.toggle();
                    if presses == 2 {
                        this.toggle_fullscreen();
                    }
                }
            ));
            area.add_controller(click);
        }
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            Propagation::Proceed,
            move |_, key, _, _| this.on_key(key)
        ));
        self.window.add_controller(keys);
        let watch = self.playbin.bus().and_then(|bus| {
            bus.add_watch_local(clone!(
                #[weak(rename_to = this)]
                self,
                #[upgrade_or]
                ControlFlow::Break,
                move |_, message| {
                    this.on_message(message);
                    ControlFlow::Continue
                }
            ))
            .ok()
        });
        self.watch.replace(watch);
        self.timer.replace(Some(glib::timeout_add_local(
            Duration::from_millis(250),
            clone!(
                #[weak(rename_to = this)]
                self,
                #[upgrade_or]
                ControlFlow::Break,
                move || {
                    this.tick();
                    ControlFlow::Continue
                }
            ),
        )));
        self.window.connect_close_request(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            Propagation::Proceed,
            move |_| {
                if let Some(timer) = this.timer.take() {
                    timer.remove();
                }
                this.watch.take();
                let _ = this.playbin.set_state(gst::State::Null);
                PLAYER.set(None);
                Propagation::Proceed
            }
        ));
    }

    // --- Reproducción -------------------------------------------------------

    fn current(&self) -> PathBuf {
        self.playlist.borrow()[self.index.get()].clone()
    }

    fn has_next(&self) -> bool {
        self.index.get() + 1 < self.playlist.borrow().len()
    }

    fn load(&self) {
        let path = self.current();
        let _ = self.playbin.set_state(gst::State::Null);
        self.duration.set(None);
        self.seek.set_range(0.0, 1.0);
        self.seek.set_value(0.0);
        self.cover.set_icon_name(Some("audio-x-generic"));
        self.cover.set_pixel_size(160);
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        self.audio_title.set_markup(&format!(
            "<big><b>{}</b></big>",
            glib::markup_escape_text(&stem)
        ));
        let is_video =
            media_kind(&path) == Some(Media::Video) && self.stage.child_by_name("video").is_some();
        self.stage
            .set_visible_child_name(if is_video { "video" } else { "audio" });
        self.full_button.set_visible(is_video);
        if self.fullscreen.get() && !is_video {
            self.toggle_fullscreen();
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        self.window
            .set_title(Some(&format!("{name} — AidyCExplorer")));
        self.prev_button.set_sensitive(self.index.get() > 0);
        self.next_button.set_sensitive(self.has_next());
        self.playbin.set_property("uri", uri_of(&path));
        self.volume_pending.set(true);
        self.set_playing(true);
    }

    fn set_playing(&self, playing: bool) {
        // Un fallo llega también por el bus, y ahí se le muestra al usuario.
        let _ = self.playbin.set_state(if playing {
            gst::State::Playing
        } else {
            gst::State::Paused
        });
        self.playing.set(playing);
        let (icon, tooltip) = if playing {
            ("media-playback-pause-symbolic", "Pausa (Espacio)")
        } else {
            ("media-playback-start-symbolic", "Reproducir (Espacio)")
        };
        self.play_button.set_icon_name(icon);
        self.play_button.set_tooltip_text(Some(tooltip));
    }

    fn toggle(self: &Rc<Self>) {
        self.set_playing(!self.playing.get());
    }

    fn next(self: &Rc<Self>) {
        if self.has_next() {
            self.index.set(self.index.get() + 1);
            self.load();
        }
    }

    fn previous(self: &Rc<Self>) {
        // Como casi todos: pasados unos segundos, vuelve al principio.
        if self.position() > 3.0 || self.index.get() == 0 {
            self.seek_to(0.0);
            return;
        }
        self.index.set(self.index.get() - 1);
        self.load();
    }

    fn position(&self) -> f64 {
        self.playbin
            .query_position::<gst::ClockTime>()
            .map_or(0.0, |position| position.seconds_f64())
    }

    fn seek_to(&self, seconds: f64) {
        let seconds = seconds
            .min(self.duration.get().unwrap_or(f64::MAX))
            .max(0.0);
        // Falla mientras el archivo aún no está listo; no hay nada que saltar.
        let _ = self.playbin.seek_simple(
            gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT,
            gst::ClockTime::from_nseconds((seconds * 1e9) as u64),
        );
    }

    fn tick(&self) {
        if self.duration.get().is_none() {
            let duration = self
                .playbin
                .query_duration::<gst::ClockTime>()
                .map(|duration| duration.seconds_f64());
            if let Some(duration) = duration.filter(|duration| *duration > 0.0) {
                self.duration.set(Some(duration));
                self.seek.set_range(0.0, duration);
            }
        }
        let position = self.position();
        if let Some(duration) = self.duration.get() {
            self.seek.set_value(position.min(duration));
        }
        self.time_label.set_text(&format!(
            "{} / {}",
            format_clock(Some(position)),
            format_clock(self.duration.get())
        ));
    }

    fn on_message(self: &Rc<Self>, message: &gst::Message) {
        match message.view() {
            gst::MessageView::Eos(_) if self.has_next() => self.next(),
            gst::MessageView::Eos(_) => {
                self.set_playing(false);
                self.seek_to(0.0);
            }
            gst::MessageView::Error(error) => {
                self.set_playing(false);
                // Un fallo suele traer varios errores seguidos: al parar se descarta el resto.
                let _ = self.playbin.set_state(gst::State::Null);
                self.show_error(error.error().message());
            }
            gst::MessageView::StateChanged(change)
                if change.current() == gst::State::Playing
                    && message.src() == Some(self.playbin.upcast_ref())
                    && self.volume_pending.replace(false) =>
            {
                // PipeWire/PulseAudio recuperan el último volumen guardado para
                // «AidyCExplorer», que puede ser 0. Manda nuestro control: se
                // aplica ahora y otra vez cuando esa restauración ya pasó.
                self.apply_volume();
                glib::timeout_add_local_once(
                    Duration::from_millis(400),
                    clone!(
                        #[weak(rename_to = this)]
                        self,
                        move || this.apply_volume()
                    ),
                );
            }
            gst::MessageView::Tag(tag) => {
                if let Some(cover) = cover_from(&tag.tags()) {
                    self.cover.set_paintable(Some(&cover));
                    self.cover.set_pixel_size(240);
                }
            }
            _ => {}
        }
    }

    fn apply_volume(&self) {
        self.playbin.set_property("mute", false);
        self.playbin.set_property("volume", self.volume.value());
    }

    fn show_error(&self, text: &str) {
        let name = self.current();
        let name = name.file_name().unwrap_or_default().to_string_lossy();
        let dialog = Dialog::message(
            &self.window,
            &format!("No se puede reproducir {name}"),
            text,
        );
        dialog.button("Cerrar", "", Answer::Cancel);
        glib::spawn_future_local(async move {
            dialog.run().await;
        });
    }

    // --- Ventana ------------------------------------------------------------

    fn toggle_fullscreen(&self) {
        let fullscreen = !self.fullscreen.get();
        self.fullscreen.set(fullscreen);
        self.controls.set_visible(!fullscreen);
        if fullscreen {
            self.window.fullscreen();
        } else {
            self.window.unfullscreen();
        }
    }

    fn on_key(self: &Rc<Self>, key: Key) -> Propagation {
        if popover_has_focus(&self.window) {
            return Propagation::Proceed;
        }
        let key = key.name().unwrap_or_default();
        match key.as_str() {
            "space" | "k" | "K" => self.toggle(),
            "Left" => self.seek_to(self.position() - SEEK_STEP),
            "Right" => self.seek_to(self.position() + SEEK_STEP),
            "n" | "N" => self.next(),
            "p" | "P" => self.previous(),
            "f" | "F" if self.full_button.is_visible() => self.toggle_fullscreen(),
            "Escape" if self.fullscreen.get() => self.toggle_fullscreen(),
            "Escape" => self.window.close(),
            _ => return Propagation::Proceed,
        }
        Propagation::Stop
    }
}

fn cover_from(tags: &gst::TagList) -> Option<gdk::Texture> {
    let sample = tags
        .get::<gst::tags::Image>()
        .map(|value| value.get())
        .or_else(|| {
            tags.get::<gst::tags::PreviewImage>()
                .map(|value| value.get())
        })?;
    let data = sample.buffer()?.map_readable().ok()?;
    gdk::Texture::from_bytes(&glib::Bytes::from(data.as_slice())).ok()
}
