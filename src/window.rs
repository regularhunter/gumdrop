// SPDX-FileCopyrightText: 2022  Emmanuele Bassi
// SPDX-FileCopyrightText: 2025  Hunter Wardlaw
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    str::FromStr,
    time::Instant,
};

use adw::subclass::prelude::*;
use glib::{clone, closure_local};
use gtk::{gdk, gio, glib, prelude::*, CompositeTemplate};
use log::{debug, warn};

use crate::{
    application::ApplicationAction,
    audio::{AudioPlayer, RepeatMode, ReplayGainMode, Song},
    config::APPLICATION_ID,
    drag_overlay::DragOverlay,
    i18n::{i18n, i18n_f, ni18n_f, ni18n_k},
    library::{scanner, LibraryDB},
    lastfm_dialog::LastfmDialog,
    library_view::{self, LibraryView, QueueAction},
    playback_control::PlaybackControl,
    queue_view::QueueView,
    queue_row::QueueRow,
    search::FuzzyFilter,
    song_cover::SongCover,
    song_details::SongDetails,
    sort::FuzzySorter,
    utils,
    volume_control::VolumeControl,
    waveform_view::WaveformView,
};

pub enum WindowMode {
    InitialView,
    MainView,
}

// Where queue_songs() puts the new songs
enum QueueMode {
    // At the end of the queue
    Append,
    // Right after the current song
    PlayNext,
    // At the end of the queue then play this file
    PlayFrom(gio::File),
}

const ATTRIBUTE_HOST_PATH: &str = "xattr::document-portal.host-path";

mod imp {
    use glib::{ParamSpec, ParamSpecBoolean, ParamSpecEnum, Value};
    use once_cell::sync::Lazy;

    use super::*;

    #[derive(CompositeTemplate)]
    #[template(resource = "/org/gnome/Gumdrop/window.ui")]
    pub struct Window {
        // Template widgets
        #[template_child]
        pub drag_overlay: TemplateChild<DragOverlay>,
        #[template_child]
        pub toast_overlay: TemplateChild<adw::ToastOverlay>,
        #[template_child]
        pub main_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub status_page: TemplateChild<adw::StatusPage>,
        #[template_child]
        pub song_cover: TemplateChild<SongCover>,
        #[template_child]
        pub song_details: TemplateChild<SongDetails>,
        #[template_child]
        pub song_format_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub waveform_view: TemplateChild<WaveformView>,
        #[template_child]
        pub elapsed_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub remaining_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub playback_control: TemplateChild<PlaybackControl>,
        #[template_child]
        pub split_view: TemplateChild<adw::OverlaySplitView>,
        #[template_child]
        pub queue_view: TemplateChild<QueueView>,
        #[template_child]
        pub sidebar_stack: TemplateChild<adw::ViewStack>,
        #[template_child]
        pub library_view: TemplateChild<LibraryView>,
        #[template_child]
        pub album_view: TemplateChild<LibraryView>,
        #[template_child]
        pub playlists_view: TemplateChild<LibraryView>,
        #[template_child]
        pub add_folder_button: TemplateChild<gtk::Button>,

        pub provider: gtk::CssProvider,
        pub settings: gio::Settings,

        pub queue_shuffled: Cell<bool>,
        pub queue_visible: Cell<bool>,
        pub queue_selection: Cell<bool>,
        pub queue_search: Cell<bool>,
        pub replaygain_mode: Cell<ReplayGainMode>,
        pub loading_songs: Cell<bool>,
        pub scanning_library: Cell<bool>,

        pub queue_filtermodel: RefCell<Option<gio::ListModel>>,

        pub notify_playing_id: RefCell<Option<glib::SignalHandlerId>>,
        pub notify_position_id: RefCell<Option<glib::SignalHandlerId>>,
        pub notify_song_id: RefCell<Option<glib::SignalHandlerId>>,
        pub notify_cover_id: RefCell<Option<glib::SignalHandlerId>>,
        pub notify_nsongs_id: RefCell<Option<glib::SignalHandlerId>>,
        pub notify_current_id: RefCell<Option<glib::SignalHandlerId>>,
        pub notify_repeat_mode_id: RefCell<Option<glib::SignalHandlerId>>,
        pub notify_peaks_id: RefCell<Option<glib::SignalHandlerId>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Window {
        const NAME: &'static str = "GumdropWindow";
        type Type = super::Window;
        type ParentType = adw::ApplicationWindow;

        fn class_init(klass: &mut Self::Class) {
            Self::bind_template(klass);

            klass.install_action("win.play", None, move |win, _, _| {
                debug!("Window::win.play()");
                if let Some(p) = win.player() {
                    p.toggle_play();
                }
            });
            klass.install_action("win.seek-backwards", None, move |win, _, _| {
                debug!("Window::win.seek-backwards");
                if let Some(p) = win.player() {
                    p.seek_backwards();
                }
            });
            klass.install_action("win.seek-forward", None, move |win, _, _| {
                debug!("Window::win.seek-forward");
                if let Some(p) = win.player() {
                    p.seek_forward();
                }
            });
            klass.install_action("win.previous", None, move |win, _, _| {
                debug!("Window::win.previous()");
                if let Some(p) = win.player() {
                    p.skip_previous();
                }
            });
            klass.install_action("win.next", None, move |win, _, _| {
                debug!("Window::win.next()");
                if let Some(p) = win.player() {
                    p.skip_next();
                }
            });
            klass.install_action("queue.repeat-mode", None, move |win, _, _| {
                debug!("Window::queue.repeat()");
                if let Some(p) = win.player() {
                    p.toggle_repeat_mode();
                }
            });
            klass.install_action_async("queue.add-song", None, |win, _, _| async move {
                debug!("Window::win.add-song()");
                let filters = gio::ListStore::new::<gtk::FileFilter>();
                let filter = gtk::FileFilter::new();
                gtk::FileFilter::set_name(&filter, Some(&i18n("Audio files")));
                filter.add_mime_type("audio/*");
                filters.append(&filter);

                let xdg_music = match glib::user_special_dir(glib::UserDirectory::Music) {
                    Some(p) => p,
                    None => glib::current_dir(),
                };

                let dialog = gtk::FileDialog::builder()
                    .accept_label(&i18n("_Add Song"))
                    .filters(&filters)
                    .initial_folder(&gio::File::for_path(&xdg_music))
                    .modal(true)
                    .title(&i18n("Open File"))
                    .build();

                if let Ok(files) = dialog.open_multiple_future(Some(&win)).await {
                    if files.n_items() == 0 {
                        win.add_toast(i18n("Unable to access files"));
                    } else {
                        win.add_files_to_queue(&files);
                    }
                }
            });
            klass.install_action_async("queue.add-folder", None, |win, _, _| async move {
                debug!("Window::win.add-folder()");
                let xdg_music = match glib::user_special_dir(glib::UserDirectory::Music) {
                    Some(p) => p,
                    None => glib::current_dir(),
                };

                let dialog = gtk::FileDialog::builder()
                    .accept_label(&i18n("_Add Folder"))
                    .initial_folder(&gio::File::for_path(&xdg_music))
                    .modal(true)
                    .title(&i18n("Open Folder"))
                    .build();

                if let Ok(files) = dialog.select_multiple_folders_future(Some(&win)).await {
                    if files.n_items() == 0 {
                        win.add_toast(i18n("Unable to access files"));
                    } else {
                        win.add_files_to_queue(&files);
                    }
                }
            });
            klass.install_action("win.connect-lastfm", None, move |win, _, _| {
                debug!("Window::win.connect-lastfm()");
                adw::prelude::AdwDialogExt::present(&LastfmDialog::new(), Some(win));
            });
            klass.install_action_async("win.open-directory", None, async move |win, _, _| {
                debug!("Window::win.open-directory()");
                win.open_song_directory().await
            });
            klass.install_action("queue.clear", None, move |win, _, _| {
                debug!("Window::queue.clear()");
                win.clear_queue();
            });
            klass.install_action_async("library.add-folder", None, |win, _, _| async move {
                debug!("Window::library.add-folder()");
                win.add_folders_to_library().await;
            });
            klass.install_action_async("library.clear", None, |win, _, _| async move {
                debug!("Window::library.clear()");
                win.clear_library().await;
            });
            klass.install_action_async("library.rescan", None, |win, _, _| async move {
                debug!("Window::library.rescan()");
                win.rescan_library().await;
            });

            klass.install_property_action("queue.toggle", "queue-visible");
            klass.install_property_action("queue.shuffle", "queue-shuffled");
            klass.install_property_action("queue.select", "queue-selection");
            klass.install_property_action("queue.search", "queue-search");
            klass.install_property_action("win.replaygain", "replaygain-mode");

            klass.install_action(
                "win.skip-to",
                Some(glib::VariantTy::UINT32),
                move |win, _, param| {
                    if let Some(pos) = param.and_then(u32::from_variant) {
                        if let Some(player) = win.player() {
                            player.skip_to(pos);
                            player.play();
                        }
                    }
                },
            );
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }

        fn new() -> Self {
            Self {
                song_details: TemplateChild::default(),
                song_format_label: TemplateChild::default(),
                song_cover: TemplateChild::default(),
                split_view: TemplateChild::default(),
                toast_overlay: TemplateChild::default(),
                drag_overlay: TemplateChild::default(),
                playback_control: TemplateChild::default(),
                waveform_view: TemplateChild::default(),
                elapsed_label: TemplateChild::default(),
                remaining_label: TemplateChild::default(),
                main_stack: TemplateChild::default(),
                status_page: TemplateChild::default(),
                add_folder_button: TemplateChild::default(),
                queue_view: TemplateChild::default(),
                sidebar_stack: TemplateChild::default(),
                library_view: TemplateChild::default(),
                album_view: TemplateChild::default(),
                playlists_view: TemplateChild::default(),
                loading_songs: Cell::new(false),
                scanning_library: Cell::new(false),
                queue_shuffled: Cell::new(false),
                queue_visible: Cell::new(true),
                queue_selection: Cell::new(false),
                queue_search: Cell::new(false),
                queue_filtermodel: RefCell::default(),
                replaygain_mode: Cell::new(ReplayGainMode::default()),
                provider: gtk::CssProvider::new(),
                settings: utils::settings_manager(),
                notify_playing_id: RefCell::new(None),
                notify_position_id: RefCell::new(None),
                notify_song_id: RefCell::new(None),
                notify_cover_id: RefCell::new(None),
                notify_nsongs_id: RefCell::new(None),
                notify_current_id: RefCell::new(None),
                notify_repeat_mode_id: RefCell::new(None),
                notify_peaks_id: RefCell::new(None),
            }
        }
    }

    impl ObjectImpl for Window {
        fn constructed(&self) {
            self.parent_constructed();

            if APPLICATION_ID.ends_with("Devel") {
                self.obj().add_css_class("devel");
            }
        }

        fn properties() -> &'static [ParamSpec] {
            static PROPERTIES: Lazy<Vec<ParamSpec>> = Lazy::new(|| {
                vec![
                    ParamSpecBoolean::builder("queue-shuffled").build(),
                    ParamSpecBoolean::builder("queue-visible").build(),
                    ParamSpecBoolean::builder("queue-selection").build(),
                    ParamSpecBoolean::builder("queue-search").build(),
                    ParamSpecEnum::builder::<ReplayGainMode>("replaygain-mode").build(),
                ]
            });
            PROPERTIES.as_ref()
        }

        fn set_property(&self, _id: usize, value: &Value, pspec: &ParamSpec) {
            let obj = self.obj();
            match pspec.name() {
                "queue-shuffled" => obj.set_queue_shuffled(value.get::<bool>().unwrap()),
                "queue-visible" => obj.set_queue_visible(value.get::<bool>().unwrap()),
                "queue-selection" => obj.set_queue_selection(value.get::<bool>().unwrap()),
                "queue-search" => obj.set_queue_search(value.get::<bool>().unwrap()),
                "replaygain-mode" => obj.set_replaygain(value.get::<ReplayGainMode>().unwrap()),
                _ => unimplemented!(),
            }
        }

        fn property(&self, _id: usize, pspec: &ParamSpec) -> Value {
            let obj = self.obj();
            match pspec.name() {
                "queue-shuffled" => obj.queue_shuffled().to_value(),
                "queue-visible" => obj.queue_visible().to_value(),
                "queue-selection" => obj.queue_selection().to_value(),
                "queue-search" => obj.queue_search().to_value(),
                "replaygain-mode" => obj.replaygain().to_value(),
                _ => unimplemented!(),
            }
        }
    }

    impl WidgetImpl for Window {}
    impl WindowImpl for Window {}
    impl ApplicationWindowImpl for Window {}
    impl AdwApplicationWindowImpl for Window {}
}

glib::wrapper! {
    pub struct Window(ObjectSubclass<imp::Window>)
        @extends gtk::Widget, gtk::Window, gtk::ApplicationWindow, adw::ApplicationWindow,
        @implements gio::ActionGroup, gio::ActionMap, gtk::Accessible, gtk::Buildable,
                    gtk::ConstraintTarget, gtk::Native, gtk::Root, gtk::ShortcutManager;
}

impl Window {
    pub fn new<P: IsA<gtk::Application>>(application: &P) -> Self {
        let win = glib::Object::builder::<Window>()
            .property("application", application)
            .build();

        win.setup_waveform();
        win.setup_actions();
        win.setup_queue();
        win.setup_drop_target();
        win.setup_provider();
        win.bind_state();
        win.bind_queue();
        win.connect_signals();
        win.setup_library();
        win.restore_window_state();
        win.set_initial_state();

        win
    }

    fn app(&self) -> Option<crate::application::Application> {
        self.application()
            .and_then(|app| app.downcast::<crate::application::Application>().ok())
    }

    fn library(&self) -> Option<LibraryDB> {
        self.app().and_then(|app| app.library())
    }

    fn library_has_tracks(&self) -> bool {
        self.library()
            .and_then(|db| db.track_count().ok())
            .is_some_and(|n| n > 0)
    }

    fn library_views(&self) -> [LibraryView; 3] {
        let imp = self.imp();
        [
            imp.library_view.get(),
            imp.album_view.get(),
            imp.playlists_view.get(),
        ]
    }

    fn visible_library_view(&self) -> Option<LibraryView> {
        self.imp()
            .sidebar_stack
            .visible_child()
            .and_downcast::<LibraryView>()
    }

    fn setup_library(&self) {
        let imp = self.imp();

        for view in self.library_views() {
            view.set_library(self.library());
            view.set_queue_handler(clone!(
                #[weak(rename_to = win)]
                self,
                move |paths, action| win.queue_tracks(paths, action)
            ));

            view.library_searchbar().connect_notify_local(
                Some("search-mode-enabled"),
                clone!(
                    #[weak(rename_to = win)]
                    self,
                    move |searchbar, _| {
                        win.set_queue_search(searchbar.is_search_mode());
                    }
                ),
            );
        }

        imp.sidebar_stack.connect_visible_child_name_notify(clone!(
            #[weak(rename_to = win)]
            self,
            move |_| win.sidebar_page_changed()
        ));
        self.sidebar_page_changed();
    }

    fn sidebar_page_changed(&self) {
        let imp = self.imp();

        imp.queue_view.set_search(false);
        for view in self.library_views() {
            view.set_search(false);
            view.library_searchbar()
                .set_key_capture_widget(gtk::Widget::NONE);
        }
        if imp.queue_search.replace(false) {
            self.notify("queue-search");
        }

        let queue_searchbar = imp.queue_view.queue_searchbar();
        if let Some(view) = self.visible_library_view() {
            queue_searchbar.set_key_capture_widget(gtk::Widget::NONE);
            view.library_searchbar()
                .set_key_capture_widget(Some(self.upcast_ref::<gtk::Widget>()));
        } else {
            queue_searchbar.set_key_capture_widget(Some(self.upcast_ref::<gtk::Widget>()));
        }
    }

    fn update_library_actions(&self) {
        let imp = self.imp();
        let scanning = imp.scanning_library.get();
        let loading = imp.loading_songs.get();

        self.action_set_enabled("library.add-folder", !scanning);
        self.action_set_enabled("library.rescan", !scanning);
        self.action_set_enabled("library.clear", !scanning && !loading);
    }

    async fn rescan_library(&self) {
        let db = match self.library() {
            Some(db) => db,
            None => return,
        };

        self.imp().scanning_library.set(true);
        self.update_library_actions();
        self.add_toast(i18n("Rescanning the library…"));

        let res = gio::spawn_blocking(move || scanner::rescan(&db)).await;

        self.imp().scanning_library.set(false);
        self.update_library_actions();

        match res {
            Ok(Ok(summary)) => {
                self.reload_library();

                let mut changes = Vec::new();
                if summary.added > 0 {
                    changes.push(ni18n_f(
                        // Translators: the `{}` must be left unmodified;
                        // it will be expanded to the number of songs
                        "{} song added",
                        "{} songs added",
                        summary.added as u32,
                        &[&summary.added.to_string()],
                    ));
                }
                if summary.removed > 0 {
                    changes.push(ni18n_f(
                        // Translators: the `{}` must be left unmodified;
                        // it will be expanded to the number of songs
                        "{} song removed",
                        "{} songs removed",
                        summary.removed as u32,
                        &[&summary.removed.to_string()],
                    ));
                }

                if changes.is_empty() {
                    self.add_toast(i18n("Library rescanned"));
                } else {
                    self.add_toast(i18n_f(
                        // Translators: the `{}` must be left unmodified; it will be
                        // expanded to what changed, e.g. "3 songs added, 1 song removed"
                        "Library rescanned: {}",
                        &[&changes.join(", ")],
                    ));
                }
            }
            Ok(Err(e)) => {
                warn!("Unable to rescan the library: {}", e);
                self.add_toast(i18n("Unable to rescan the library"));
            }
            Err(_) => warn!("Rescanning the library panicked"),
        }
    }

    async fn add_folders_to_library(&self) {
        let db = match self.library() {
            Some(db) => db,
            None => return,
        };

        let xdg_music = match glib::user_special_dir(glib::UserDirectory::Music) {
            Some(p) => p,
            None => glib::current_dir(),
        };

        let dialog = gtk::FileDialog::builder()
            .accept_label(&i18n("_Add Folder"))
            .initial_folder(&gio::File::for_path(&xdg_music))
            .modal(true)
            .title(&i18n("Add Folder to Library"))
            .build();

        let files = match dialog.select_multiple_folders_future(Some(self)).await {
            Ok(files) => files,
            Err(_) => return,
        };
        let folders: Vec<PathBuf> = (0..files.n_items())
            .filter_map(|i| files.item(i).and_downcast::<gio::File>())
            .filter_map(|f| f.path())
            .collect();
        if folders.is_empty() {
            self.add_toast(i18n("Unable to access files"));
            return;
        }

        // Scanning can take a while so only one scan runs at a time and the library isn't
        // cleared halfway through
        self.imp().scanning_library.set(true);
        self.update_library_actions();
        self.add_toast(i18n("Adding songs to the library…"));

        let res = gio::spawn_blocking(move || {
           folders
                .iter()
                .try_fold(scanner::ScanSummary::default(), |total, folder| {
                    scanner::scan_folder(&db, folder).map(|added| scanner::ScanSummary {
                        songs: total.songs + added.songs,
                        playlists: total.playlists + added.playlists,
                    })
                })
        })
        .await;

        self.imp().scanning_library.set(false);
        self.update_library_actions();

        match res {
            Ok(Ok(added)) if added.songs == 0 && added.playlists == 0 => {
                self.add_toast(i18n("No new songs found"))
            }
            Ok(Ok(added)) => {
                debug!(
                    "Added {} songs and {} playlists to the library",
                    added.songs, added.playlists
                );
                self.reload_library();
                if added.songs > 0 {
                    let n = added.songs;
                    self.add_toast(ni18n_f(
                        // Translators: the `{}` must be left unmodified;
                        // it will be expanded to the number of songs added
                        "Added one song to the library",
                        "Added {} songs to the library",
                        n as u32,
                        &[&n.to_string()],
                    ));
                } else {
                    let n = added.playlists;
                    self.add_toast(ni18n_f(
                        // Translators: the `{}` must be left unmodified;
                        // it will be expanded to the number of playlists added
                        "Added one playlist to the library",
                        "Added {} playlists to the library",
                        n as u32,
                        &[&n.to_string()],
                    ));
                }
            }
            Ok(Err(e)) => {
                warn!("Unable to add the folder to the library: {}", e);
                self.add_toast(i18n("Unable to add the folder to the library"));
            }
            Err(_) => warn!("Scanning the folder panicked"),
        }
    }

    // Asks for confirmation then removes everything from the library database.
    // The music files and the queue are left alone
    async fn clear_library(&self) {
        use adw::prelude::{AlertDialogExt, AlertDialogExtManual};

        let db = match self.library() {
            Some(db) => db,
            None => return,
        };

        let dialog = adw::AlertDialog::builder()
            .heading(i18n("Clear Library?"))
            .body(i18n(
                "All artists, albums, and songs will be removed from your library. \
                 Your music files and the queue will not be affected.",
            ))
            .close_response("cancel")
            .default_response("cancel")
            .build();
        dialog.add_response("cancel", &i18n("_Cancel"));
        dialog.add_response("clear", &i18n("_Clear"));
        dialog.set_response_appearance("clear", adw::ResponseAppearance::Destructive);

        if dialog.choose_future(Some(self)).await != "clear" {
            return;
        }

        match gio::spawn_blocking(move || db.clear()).await {
            Ok(Ok(n)) => {
                debug!("Removed {} songs from the library", n);
                self.reload_library();
                self.add_toast(i18n("Library cleared"));
            }
            Ok(Err(e)) => {
                warn!("Unable to clear the library: {}", e);
                self.add_toast(i18n("Unable to clear the library"));
            }
            Err(_) => warn!("Clearing the library panicked"),
        }
    }

    pub fn reload_library(&self) {
        for view in self.library_views() {
            view.reload();
        }
        self.prune_library_covers();

        if self.imp().main_stack.visible_child_name().as_deref() == Some("initial-view") {
            self.set_initial_state();
        }
    }

    fn prune_library_covers(&self) {
        let db = match self.library() {
            Some(db) => db,
            None => return,
        };

        glib::spawn_future_local(async move {
            match gio::spawn_blocking(move || library_view::prune_cover_cache(&db)).await {
                Ok(Ok(())) => (),
                Ok(Err(e)) => warn!("Unable to prune the library cover cache: {}", e),
                Err(_) => warn!("Pruning the library cover cache panicked"),
            }
        });
    }

    fn queue_tracks(&self, paths: Vec<PathBuf>, action: QueueAction) {
        if self.imp().loading_songs.get() {
            self.add_toast(i18n("Please wait until the songs finish loading"));
            return;
        }

        let files: Vec<gio::File> = paths.iter().map(gio::File::for_path).collect();
        match action {
            QueueAction::Play(index) | QueueAction::PlayAll(index) => {
                // Playing a whole album or playlist only keeps the queue when
                // it holds exactly those songs
                let keep_queue = match action {
                    QueueAction::PlayAll(_) => self.player().is_some_and(|player| {
                        let uris: Vec<String> = files.iter().map(|f| f.uri().into()).collect();
                        player.queue().matches_uris(&uris)
                    }),
                    _ => true,
                };

                // If the chosen song is already queued, jump to it and leave
                // the queue as it is
                let queued_pos = files.get(index).filter(|_| keep_queue).and_then(|file| {
                    let uri = file.uri();
                    let player = self.player()?;
                    let model = player.queue().model();
                    (0..model.n_items())
                        .find(|&i| {
                            model
                                .item(i)
                                .and_downcast::<Song>()
                                .is_some_and(|s| s.uri() == uri.as_str())
                        })
                        .map(|pos| (player.clone(), pos))
                });

                if let Some((player, pos)) = queued_pos {
                    if player.queue().current_song_index() == Some(pos) {
                        // Already the current song, restart it
                        player.seek_start();
                    } else {
                        player.skip_to(pos);
                    }
                    player.play();
                } else {
                    // Otherwise replace the queue and play from the chosen song
                    let mode = match files.get(index) {
                        Some(file) => QueueMode::PlayFrom(file.clone()),
                        None => QueueMode::Append,
                    };
                    self.clear_queue();
                    self.queue_songs(files, mode);
                }

                // Get out of the way when the sidebar covers the player
                if self.imp().split_view.is_collapsed() {
                    self.set_queue_visible(false);
                }
            }
            QueueAction::PlayNext => self.queue_songs(files, QueueMode::PlayNext),
            QueueAction::Append => self.queue_songs(files, QueueMode::Append),
        }
    }

    fn player(&self) -> Option<Rc<AudioPlayer>> {
        if let Some(app) = self.application() {
            let player = app
                .downcast::<crate::application::Application>()
                .unwrap()
                .player();
            return Some(player);
        }

        None
    }

    fn setup_actions(&self) {
        let enable_recoloring = self.imp().settings.boolean("enable-recoloring");
        self.add_action_entries([gio::ActionEntry::builder("enable-recoloring")
            .state(enable_recoloring.to_variant())
            .activate(|this: &Window, action, _| {
                let state = action.state().unwrap();
                let action_state: bool = state.get().unwrap();
                let enable_recoloring = !action_state;
                action.set_state(&enable_recoloring.to_variant());

                this.imp()
                    .settings
                    .set_boolean("enable-recoloring", enable_recoloring)
                    .expect("Unable to store setting");
            })
            .build()])
    }

    fn setup_waveform(&self) {
        if let Some(player) = self.player() {
            let peaks = player.waveform_generator().peaks();
            self.imp().waveform_view.set_peaks(peaks);

            let notify_peaks_id = player.waveform_generator().connect_notify_local(
                Some("has-peaks"),
                clone!(
                    #[weak(rename_to = win)]
                    self,
                    move |generator, _| {
                        let peaks = generator.peaks();
                        win.imp().waveform_view.set_peaks(peaks);
                    }
                ),
            );
            self.imp().notify_peaks_id.replace(Some(notify_peaks_id));
        }
    }

    fn unbind_waveform(&self) {
        if let Some(player) = self.player() {
            if let Some(id) = self.imp().notify_peaks_id.take() {
                player.waveform_generator().disconnect(id);
            }
        }
    }

    fn restore_window_state(&self) {
        let settings = utils::settings_manager();
        let width = settings.int("window-width");
        let height = settings.int("window-height");
        self.set_default_size(width, height);
    }

    fn reset_queue(&self) {
        if !self.library_has_tracks() {
            self.set_queue_visible(false);
        }
        self.set_queue_shuffled(false);
        self.set_queue_selection(false);
        self.update_style(None);
    }

    fn clear_queue(&self) {
        if let Some(p) = self.player() {
            p.clear_queue();
        }
    }

    fn queue_visible(&self) -> bool {
        self.imp().queue_visible.get()
    }

    fn set_queue_visible(&self, visible: bool) {
        if visible != self.imp().queue_visible.replace(visible) {
            self.imp().split_view.set_show_sidebar(visible);
            self.notify("queue-visible");
        }
    }

    fn queue_shuffled(&self) -> bool {
        self.imp().queue_shuffled.get()
    }

    fn set_queue_shuffled(&self, shuffled: bool) {
        let imp = self.imp();

        if shuffled != imp.queue_shuffled.replace(shuffled) {
            if let Some(player) = self.player() {
                let queue = player.queue();
                let state = player.state();
                let reset_song = queue.is_first_song() && !state.playing();

                queue.set_shuffled(shuffled);

                if reset_song {
                    player.skip_to(0);
                }
            }

            self.notify("queue-shuffled");
        }
    }

    fn queue_selection(&self) -> bool {
        self.imp().queue_selection.get()
    }

    fn set_queue_selection(&self, selection: bool) {
        let imp = self.imp();

        if selection != imp.queue_selection.replace(selection) {
            if !selection {
                if let Some(player) = self.player() {
                    let queue = player.queue();
                    queue.unselect_all_songs();
                }
            }

            self.imp()
                .queue_view
                .queue_actionbar()
                .set_revealed(selection);

            self.notify("queue-selection");
        }
    }

    fn queue_search(&self) -> bool {
        self.imp().queue_search.get()
    }

    fn set_queue_search(&self, search: bool) {
        let imp = self.imp();

        if search != imp.queue_search.replace(search) {
            if let Some(view) = self.visible_library_view() {
                view.set_search(search);
            } else {
                imp.queue_view.set_search(search);
            }
            self.notify("queue-search");
        }
    }

    fn queue_songs(&self, queue: Vec<gio::File>, mode: QueueMode) {
        if queue.is_empty() {
            self.add_toast(i18n("No available song found"));
            return;
        }

        self.switch_mode(WindowMode::MainView);
        self.imp().loading_songs.set(true);

        // Disable actions on the queue (loading is atomic)
        self.action_set_enabled("queue.add-song", false);
        self.action_set_enabled("queue.add-folder", false);
        self.action_set_enabled("queue.clear", false);
        self.update_library_actions();

        self.imp().queue_view.begin_loading();

        // Begin the trace
        let now = Instant::now();

        // Turn the list of files into songs one at a time into the main loop
        let n_files = queue.len() as u32;

        let mut files = queue.into_iter();
        let mut songs = Vec::new();
        let mut cur_file: u32 = 0;
        let mut duplicates: u32 = 0;

        glib::idle_add_local(clone!(
            #[weak(rename_to = win)]
            self,
            #[upgrade_or]
            glib::ControlFlow::Break,
            move || {
                files
                    .next()
                    .map(|f| {
                        win.imp().queue_view.update_loading(cur_file, n_files);
                        if let Ok(s) = Song::from_uri(f.uri().as_str()) {
                            if let Some(player) = win.player() {
                                let queue = player.queue();
                                if queue.contains(&s) {
                                    duplicates += 1;
                                } else {
                                    songs.push(s);
                                    cur_file += 1;
                                }
                            }
                        }
                    })
                    .map(|_| glib::ControlFlow::Continue)
                    .unwrap_or_else(|| {
                        debug!(
                            "Total loading time for {} files: {} ms",
                            n_files,
                            now.elapsed().as_millis()
                        );

                        // Re-enable the actions
                        win.action_set_enabled("queue.add-song", true);
                        win.action_set_enabled("queue.add-folder", true);
                        win.action_set_enabled("queue.clear", true);
                        win.imp().loading_songs.set(false);
                        win.update_library_actions();
                        win.imp().queue_view.end_loading();

                        if songs.is_empty() {
                            if duplicates == 0 {
                                win.add_toast(i18n("No songs found"));
                            } else if duplicates == 1 {
                                win.add_toast(i18n("The song is already in the queue"));
                            } else {
                                win.add_toast(i18n("The songs are already in the queue"));
                            }
                        } else if let Some(player) = win.player() {
                            let queue = player.queue();
                            let was_empty = queue.is_empty();
                            let pos = match mode {
                                QueueMode::PlayNext => queue
                                    .current_song_index()
                                    .map_or(queue.n_songs(), |current| current + 1),
                                _ => queue.n_songs(),
                            };

                            // Bulk add to avoid hammering the UI with list model updates
                            queue.insert_songs(pos, &songs);

                            win.add_songs_to_library(&songs);

                            // Store the current state of the queue
                            utils::store_queue(queue);

                            debug!(
                                "Queue was empty: {}, new size: {}",
                                was_empty,
                                queue.n_songs()
                            );
                            if let QueueMode::PlayFrom(ref play_file) = mode {
                                // Started from the library: play the chosen song
                                let uri = play_file.uri();
                                let model = queue.model();
                                let pos = (0..model.n_items()).find(|&i| {
                                    model
                                        .item(i)
                                        .and_downcast::<Song>()
                                        .is_some_and(|s| s.uri() == uri.as_str())
                                });
                                player.skip_to(pos.unwrap_or(0));
                                player.play();
                            } else if was_empty {
                                player.skip_to(0);
                            }

                            // Allow jumping to the song that was just added
                            let play_next = matches!(mode, QueueMode::PlayNext);
                            if let QueueMode::PlayFrom(_) = mode {
                                // Nothing to announce, the song is already playing
                            } else if songs.len() == 1 {
                                // If a single song is added and the queue was empty then
                                // start playing immediately. Otherwise, let the user choose whether
                                // to jump to the newly added song
                                if was_empty {
                                    player.play();
                                } else {
                                    let msg = if play_next {
                                        i18n("The song will play next")
                                    } else {
                                        i18n("Added a new song")
                                    };
                                    win.add_skip_to_toast(msg, i18n("Play"), pos);
                                }
                            } else {
                                let msg = if play_next {
                                    ni18n_f(
                                        // Translators: the `{}` must be left unmodified;
                                        // it will be expanded to the number of songs
                                        "One song will play next",
                                        "{} songs will play next",
                                        songs.len() as u32,
                                        &[&songs.len().to_string()],
                                    )
                                } else {
                                    ni18n_f(
                                        // Translators: the `{}` must be left unmodified;
                                        // it will be expanded to the number of songs added
                                        // to the queue
                                        "Added one song",
                                        "Added {} songs",
                                        songs.len() as u32,
                                        &[&songs.len().to_string()],
                                    )
                                };

                                win.add_toast(msg);
                            }
                        }

                        glib::ControlFlow::Break
                    })
            }
        ));
    }

    // Records the songs in the persistent library in a worker thread
    // Songs that are already indexed and unchanged are skipped
    fn add_songs_to_library(&self, songs: &[Song]) {
        let app = match self.app() {
            Some(app) => app,
            None => return,
        };
        let db = match app.library() {
            Some(db) => db,
            None => return,
        };
        let sender = app.sender();

        let paths: Vec<PathBuf> = songs.iter().filter_map(|s| s.file().path()).collect();
        let res = std::thread::Builder::new()
            .name("library-index".to_string())
            .spawn(move || match scanner::index_files(&db, paths) {
                Ok(0) => (),
                Ok(n) => {
                    debug!("Added {} songs to the library", n);
                    let _ = sender.send_blocking(ApplicationAction::LibraryChanged);
                }
                Err(e) => warn!("Unable to add songs to the library: {}", e),
            });
        if let Err(e) = res {
            warn!("Unable to start the library indexing thread: {}", e);
        }
    }

    fn add_files_to_queue(&self, model: &gio::ListModel) {
        let mut queue: Vec<gio::File> = vec![];
        let mut folders: Vec<PathBuf> = vec![];

        for pos in 0..model.n_items() {
            let file = model.item(pos).unwrap().downcast::<gio::File>().unwrap();

            if let Ok(info) = file.query_info(
                "standard::name,standard::display-name,standard::type,standard::content-type",
                gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
                gio::Cancellable::NONE,
            ) {
                match info.file_type() {
                    gio::FileType::Regular => {
                        if let Some(content_type) = info.content_type() {
                            if gio::content_type_is_mime_type(&content_type, "audio/*") {
                                debug!("Adding file '{}' to the queue", file.uri());
                                queue.push(file);
                            }
                        }
                    }
                    gio::FileType::Directory => {
                        debug!("Adding folder '{}' to the queue", file.uri());
                        if let Some(path) = file.path() {
                            folders.push(path);
                        }
                        let files = utils::load_files_from_folder(&file, true);
                        queue.extend(files);
                    }
                    _ => (),
                }
            }
        }

        self.remember_library_folders(folders);
        self.queue_songs(queue, QueueMode::Append);
    }

    // Remember library folders for later rescanning
    fn remember_library_folders(&self, folders: Vec<PathBuf>) {
        if folders.is_empty() {
            return;
        }
        let db = match self.library() {
            Some(db) => db,
            None => return,
        };

        let res = std::thread::Builder::new()
            .name("library-folders".to_string())
            .spawn(move || {
                if let Err(e) = db.add_folders(&folders) {
                    warn!("Unable to remember the library folders: {}", e);
                }
            });
        if let Err(e) = res {
            warn!("Unable to start the library folders thread: {}", e);
        }
    }

    // Bind the PlayerState to the UI
    fn bind_state(&self) {
        let imp = self.imp();
        if let Some(player) = self.player() {
            let state = player.state();

            // Use the PlayerState:playing property to control the play/pause button
            self.update_play_button();
            let notify_playing_id = state.connect_notify_local(
                Some("playing"),
                clone!(
                    #[weak(rename_to = win)]
                    self,
                    move |_, _| {
                        win.set_queue_selection(false);
                        win.update_play_button();
                    }
                ),
            );
            imp.notify_playing_id.replace(Some(notify_playing_id));

            // Update the position labels
            self.update_position_labels();
            let notify_position_id = state.connect_notify_local(
                Some("position"),
                clone!(
                    #[weak(rename_to = win)]
                    self,
                    move |_, _| {
                        win.update_position_labels();
                    }
                ),
            );
            imp.notify_position_id.replace(Some(notify_position_id));

            // Update the UI
            self.update_song();
            let notify_song_id = state.connect_notify_local(
                Some("song"),
                clone!(
                    #[weak(rename_to = win)]
                    self,
                    move |_, _| {
                        win.update_song();
                    }
                ),
            );
            imp.notify_song_id.replace(Some(notify_song_id));

            // Update the cover if any is available
            self.update_cover();
            let notify_cover_id = state.connect_notify_local(
                Some("cover"),
                clone!(
                    #[weak(rename_to = win)]
                    self,
                    move |_, _| {
                        win.update_cover();
                    }
                ),
            );
            imp.notify_cover_id.replace(Some(notify_cover_id));

            // Bind the song properties to the UI
            state
                .bind_property("title", &imp.song_details.get().title_label(), "label")
                .sync_create()
                .build();
            state
                .bind_property("artist", &imp.song_details.get().artist_label(), "label")
                .sync_create()
                .build();
            state
                .bind_property("album", &imp.song_details.get().album_label(), "label")
                .sync_create()
                .build();
            state
                .bind_property("audio-format", &imp.song_format_label.get(), "label")
                .transform_to(|_, format: Option<String>| Some(format.unwrap_or_default()))
                .sync_create()
                .build();
            state
                .bind_property("audio-format", &imp.song_format_label.get(), "visible")
                .transform_to(|_, format: Option<String>| Some(format.is_some()))
                .sync_create()
                .build();
            state
                .bind_property(
                    "volume",
                    &imp.playback_control.get().volume_control(),
                    "volume",
                )
                .sync_create()
                .build();
        }
    }

    fn unbind_state(&self) {
        if let Some(player) = self.player() {
            let state = player.state();

            if let Some(id) = self.imp().notify_playing_id.take() {
                state.disconnect(id);
            }
            if let Some(id) = self.imp().notify_position_id.take() {
                state.disconnect(id);
            }
            if let Some(id) = self.imp().notify_song_id.take() {
                state.disconnect(id);
            }
            if let Some(id) = self.imp().notify_cover_id.take() {
                state.disconnect(id);
            }
        }
    }

    // Bind the Queue to the UI
    fn bind_queue(&self) {
        if let Some(player) = self.player() {
            let queue = player.queue();

            let notify_nsongs_id = queue.connect_notify_local(
                Some("n-songs"),
                clone!(
                    #[weak(rename_to = win)]
                    self,
                    move |queue, _| {
                        debug!("queue.n_songs() = {}", queue.n_songs());
                        if queue.is_empty() {
                            win.set_initial_state();
                            win.reset_queue();
                        } else {
                            win.action_set_enabled("queue.toggle", true);
                            win.action_set_enabled("queue.shuffle", queue.n_songs() > 1);

                            win.action_set_enabled("win.play", true);
                            win.action_set_enabled("win.previous", true);
                            win.action_set_enabled("win.next", queue.n_songs() > 1);
                        }

                        if queue.n_songs() == 1 {
                            if let Some(p) = win.player() {
                                p.skip_next();
                            }
                        }

                        win.update_queue_time();
                    }
                ),
            );
            self.imp().notify_nsongs_id.replace(Some(notify_nsongs_id));

            let notify_repeat_mode_id = queue.connect_notify_local(
                Some("repeat-mode"),
                clone!(
                    #[weak(rename_to = win)]
                    self,
                    move |queue, _| {
                        win.imp()
                            .playback_control
                            .set_repeat_mode(queue.repeat_mode());
                    }
                ),
            );
            self.imp()
                .notify_repeat_mode_id
                .replace(Some(notify_repeat_mode_id));

            let notify_current_id = queue.connect_notify_local(
                Some("current"),
                clone!(
                    #[weak(rename_to = win)]
                    self,
                    move |queue, _| {
                        if queue.is_last_song() {
                            match queue.repeat_mode() {
                                RepeatMode::Consecutive => {
                                    win.action_set_enabled("win.next", false);
                                }
                                _ => {
                                    win.action_set_enabled("win.next", true);
                                }
                            }
                        } else {
                            win.action_set_enabled("win.next", true);
                        }
                    }
                ),
            );
            self.imp()
                .notify_current_id
                .replace(Some(notify_current_id));
        }
    }

    fn unbind_queue(&self) {
        if let Some(player) = self.player() {
            let queue = player.queue();
            if let Some(id) = self.imp().notify_nsongs_id.take() {
                queue.disconnect(id);
            }
            if let Some(id) = self.imp().notify_current_id.take() {
                queue.disconnect(id);
            }
            if let Some(id) = self.imp().notify_repeat_mode_id.take() {
                queue.disconnect(id);
            }
        }
    }

    fn connect_signals(&self) {
        self.imp().split_view.connect_notify_local(
            Some("collapsed"),
            clone!(
                #[weak(rename_to = win)]
                self,
                move |split_view, _| {
                    win.set_queue_visible(split_view.shows_sidebar());
                    win.imp()
                        .queue_view
                        .back_button()
                        .set_visible(split_view.is_collapsed());
                    for view in win.library_views() {
                        view.close_button().set_visible(split_view.is_collapsed());
                    }
                }
            ),
        );

        self.imp().split_view.connect_notify_local(
            Some("show-sidebar"),
            clone!(
                #[weak(rename_to = win)]
                self,
                move |split_view, _| {
                    win.set_queue_visible(split_view.shows_sidebar());
                }
            ),
        );

        self.imp().waveform_view.connect_closure(
            "position-changed",
            false,
            closure_local!(
                #[watch(rename_to = win)]
                self,
                move |_wv: WaveformView, position: f64| {
                    debug!("New position: {}", position);
                    if let Some(player) = win.player() {
                        let state = player.state();
                        if state.current_song().is_some() {
                            player.seek_position_rel(position);
                            player.play();
                        }
                    }
                }
            ),
        );

        self.imp()
            .playback_control
            .volume_control()
            .connect_closure(
                "volume-changed",
                false,
                closure_local!(
                    #[watch(rename_to = win)]
                    self,
                    move |_vc: VolumeControl, volume: f64| {
                        debug!("Volume changed: {}", volume);
                        if let Some(p) = win.player() {
                            p.set_volume(volume);
                        }
                    }
                ),
            );

        self.imp()
            .queue_view
            .queue_select_all_button()
            .connect_clicked(clone!(
                #[weak(rename_to = win)]
                self,
                move |_| {
                    if win.queue_search() {
                        if let Some(ref model) = *win.imp().queue_filtermodel.borrow() {
                            for idx in 0..model.n_items() {
                                let item = model.item(idx).unwrap();
                                let song = item.downcast_ref::<Song>().unwrap();
                                song.set_selected(true);
                            }
                        }
                    } else if let Some(player) = win.player() {
                        let queue = player.queue();
                        for idx in 0..queue.n_songs() {
                            let song = queue.song_at(idx).unwrap();
                            song.set_selected(true);
                        }
                    }
                }
            ));

        self.imp()
            .queue_view
            .queue_remove_button()
            .connect_clicked(clone!(
                #[weak(rename_to = win)]
                self,
                move |_| {
                    if let Some(player) = win.player() {
                        let queue = player.queue();
                        let mut remove_songs: Vec<Song> = Vec::new();
                        // Collect all songs to be removed first since objects can't be removed from 
                        // the model while iterating it
                        for idx in 0..queue.n_songs() {
                            let song = queue.song_at(idx).unwrap();
                            if song.selected() {
                                remove_songs.push(song);
                            }
                        }

                        for song in remove_songs {
                            win.remove_song(&song);
                        }

                        // Store the current state of the queue
                        utils::store_queue(queue);
                    }
                }
            ));

        self.imp()
            .queue_view
            .queue_searchbar()
            .connect_notify_local(
                Some("search-mode-enabled"),
                clone!(
                    #[weak(rename_to = win)]
                    self,
                    move |searchbar, _| {
                        win.set_queue_search(searchbar.is_search_mode());
                    }
                ),
            );

        self.imp().settings.connect_changed(
            Some("enable-recoloring"),
            clone!(
                #[weak(rename_to = this)]
                self,
                move |settings, _| {
                    debug!(
                        "GSettings:enable-recoloring: {}",
                        settings.boolean("enable-recoloring")
                    );
                    if let Some(player) = this.player() {
                        let state = player.state();
                        this.update_style(state.current_song().as_ref());
                    }
                }
            ),
        );
        let _dummy = self.imp().settings.boolean("enable-recoloring");

        self.connect_close_request(move |window| {
            debug!("Saving window state");
            let width = window.default_size().0;
            let height = window.default_size().1;

            let settings = utils::settings_manager();
            settings
                .set_int("window-width", width)
                .expect("Unable to store window-width");
            settings
                .set_int("window-height", height)
                .expect("Unable to stop window-height");

            window.unbind_queue();
            window.unbind_state();
            window.unbind_waveform();
            window.remove_provider();

            glib::Propagation::Proceed
        });

        self.imp()
            .queue_view
            .queue_searchbar()
            .set_key_capture_widget(Some(self.upcast_ref::<gtk::Widget>()));
    }

    // The initial state of the playback actions
    fn set_initial_state(&self) {
        if let Some(player) = self.player() {
            let queue = player.queue();
            self.action_set_enabled("win.play", !queue.is_empty());
            self.action_set_enabled("win.previous", !queue.is_empty());
            self.action_set_enabled("win.next", !queue.is_last_song());

            let has_library = self.library_has_tracks();
            self.action_set_enabled("queue.toggle", !queue.is_empty() || has_library);
            self.action_set_enabled("queue.shuffle", queue.n_songs() > 1);
            self.action_set_enabled("win.replaygain", player.replaygain_available());

            let replaygain = self.imp().settings.enum_("replay-gain").into();
            self.set_replaygain(replaygain);

            // Manually set player state because set_replaygain
            // only updates player state when the value changes
            player.set_replaygain(replaygain);

            self.imp()
                .playback_control
                .set_repeat_mode(queue.repeat_mode());
            self.set_queue_shuffled(queue.is_shuffled());

            // Manually update the icon on the initial empty state
            // to avoid generating the UI definition file at build
            // time
            self.imp().status_page.set_icon_name(Some(APPLICATION_ID));

            let state = player.state();
            if state.playing() || !queue.is_empty() || has_library {
                self.switch_mode(WindowMode::MainView);
            } else {
                self.switch_mode(WindowMode::InitialView);
            }
        }
    }

    fn setup_queue(&self) {
        let imp = self.imp();

        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(clone!(
            #[weak(rename_to = win)]
            self,
            move |_, item| {
                let row = QueueRow::default();
                let list_item = item.downcast_ref::<gtk::ListItem>().unwrap();
                list_item.set_child(Some(&row));

                row.connect_notify_local(
                    Some("selected"),
                    clone!(
                        #[weak]
                        win,
                        move |_, _| {
                            win.update_selected_count();
                        }
                    ),
                );

                win.bind_property("queue-selection", &row, "selection-mode")
                    .sync_create()
                    .build();

                list_item
                    .bind_property("item", &row, "song")
                    .sync_create()
                    .build();

                list_item
                    .property_expression("item")
                    .chain_property::<Song>("artist")
                    .bind(&row, "song-artist", gtk::Widget::NONE);
                list_item
                    .property_expression("item")
                    .chain_property::<Song>("title")
                    .bind(&row, "song-title", gtk::Widget::NONE);
                list_item
                    .property_expression("item")
                    .chain_property::<Song>("cover")
                    .bind(&row, "song-cover", gtk::Widget::NONE);
                list_item
                    .property_expression("item")
                    .chain_property::<Song>("playing")
                    .bind(&row, "playing", gtk::Widget::NONE);
                list_item
                    .property_expression("item")
                    .chain_property::<Song>("selected")
                    .bind(&row, "selected", gtk::Widget::NONE);

                win.imp().queue_view.add_context_menu(&row);
            }
        ));

        imp.queue_view.set_remove_handler(clone!(
            #[weak(rename_to = win)]
            self,
            move |song| {
                win.remove_song(&song);
                if let Some(player) = win.player() {
                    // Store the current state of the queue
                    utils::store_queue(player.queue());
                }
            }
        ));
        imp.queue_view
            .queue_list_view()
            .set_factory(Some(&factory.upcast::<gtk::ListItemFactory>()));

        if let Some(player) = self.player() {
            let queue = player.queue();

            let filter = FuzzyFilter::new();
            let filter_model =
                gtk::FilterListModel::new(Some(queue.model().clone()), Some(filter.clone()));
            let sorter = FuzzySorter::new();
            let sorter_model = gtk::SortListModel::new(Some(filter_model), Some(sorter.clone()));
            let selection = gtk::NoSelection::new(Some(sorter_model.clone()));
            imp.queue_view
                .queue_list_view()
                .set_model(Some(selection.upcast_ref::<gtk::SelectionModel>()));
            imp.queue_view.queue_list_view().connect_activate(clone!(
                #[weak(rename_to = win)]
                self,
                #[weak]
                selection,
                move |_, pos| {
                    let song = selection
                        .upcast::<gio::ListModel>()
                        .item(pos)
                        .unwrap()
                        .downcast::<Song>()
                        .unwrap();

                    if let Some(player) = win.player() {
                        let queue = player.queue();

                        let mut real_pos = None;
                        for i in 0..queue.model().n_items() {
                            if let Some(item) = queue.model().item(i) {
                                let s = item.downcast::<Song>().unwrap();
                                if s.equals(&song) {
                                    real_pos = Some(i);
                                    break;
                                }
                            }
                        }

                        if let Some(real_pos) = real_pos {
                            if win.queue_selection() {
                                queue.select_song_at(real_pos);
                            } else if queue.current_song_index() != Some(real_pos) {
                                player.skip_to(real_pos);
                                player.play();
                            } else if !player.state().playing() {
                                player.play();
                            }
                        }
                    }
                }
            ));

            imp.queue_filtermodel
                .replace(Some(sorter_model.upcast::<gio::ListModel>()));

            imp.queue_view
                .queue_searchentry()
                .bind_property("text", &filter, "search")
                .sync_create()
                .build();
            imp.queue_view
                .queue_searchentry()
                .bind_property("text", &sorter, "search")
                .sync_create()
                .build();
            imp.queue_view
                .queue_searchentry()
                .connect_search_changed(clone!(
                    #[weak(rename_to = win)]
                    self,
                    move |_| {
                        if let Some(adjustment) = win.imp().queue_view.queue_list_view().vadjustment()
                        {
                            adjustment.set_value(0.0);
                        }
                    }
                ));
        }
    }

    fn setup_drop_target(&self) {
        let drop_target = gtk::DropTarget::builder()
            .name("file-drop-target")
            .actions(gdk::DragAction::COPY)
            .formats(&gdk::ContentFormats::for_type(gdk::FileList::static_type()))
            .build();

        drop_target.connect_drop(clone!(
            #[weak(rename_to = win)]
            self,
            #[upgrade_or]
            false,
            move |_, value, _, _| {
                if let Ok(file_list) = value.get::<gdk::FileList>() {
                    if file_list.files().is_empty() {
                        win.add_toast(i18n("Unable to access dropped files"));
                        return false;
                    }

                    let model = gio::ListStore::new::<gio::File>();
                    for f in file_list.files() {
                        model.append(&f);
                    }
                    win.add_files_to_queue(model.upcast_ref::<gio::ListModel>());
                    return true;
                }

                false
            }
        ));

        self.imp().drag_overlay.set_drop_target(&drop_target);
    }

    fn update_play_button(&self) {
        if let Some(player) = self.player() {
            let state = player.state();
            let play_button = self.imp().playback_control.play_button();
            if state.playing() {
                play_button.set_icon_name("media-playback-pause-symbolic");
            } else {
                play_button.set_icon_name("media-playback-start-symbolic");
            }
        }
    }

    fn update_position_labels(&self) {
        if let Some(player) = self.player() {
            let state = player.state();
            if state.current_song().is_some() {
                let elapsed = state.position();
                let duration = state.duration();
                let remaining = duration.checked_sub(elapsed).unwrap_or_default();
                self.set_song_time(Some(elapsed), Some(remaining));

                let position = state.position() as f64 / state.duration() as f64;
                self.set_song_position(position);
            } else {
                self.set_song_time(None, None);
                self.set_song_position(0.0);
            }
        }
    }

    fn update_song(&self) {
        if let Some(player) = self.player() {
            let state = player.state();
            self.scroll_queue_to_song();
            self.update_queue_time();
            self.update_title(state.current_song().as_ref());
            self.update_style(state.current_song().as_ref());

            let playing = state.current_song().and_then(|song| song.file().path());
            for view in self.library_views() {
                view.set_playing_track(playing.clone());
            }
        }
    }

    fn update_cover(&self) {
        if let Some(player) = self.player() {
            let state = player.state();
            let song_cover = self.imp().song_cover.get();
            if let Some(cover) = state.cover() {
                song_cover.album_image().set_cover(Some(&cover));
                song_cover.show_cover_image(true);
            } else {
                song_cover.album_image().set_cover(None);
                song_cover.show_cover_image(false);
            }
        }
    }

    fn update_queue_time(&self) {
        if let Some(player) = self.player() {
            let queue = player.queue();
            let n_songs = queue.n_songs();
            if let Some(current) = queue.current_song_index() {
                let mut remaining_time = 0;
                for pos in 0..n_songs {
                    let song = queue.song_at(pos).unwrap();
                    if pos >= current {
                        remaining_time += song.duration();
                    }
                }

                let remaining_min = ((remaining_time - (remaining_time % 60)) / 60) as u32;
                let remaining_hrs = (remaining_min - (remaining_min % 60)) / 60;

                let remaining_str = if remaining_hrs > 0 {
                    // Translators: the `{}` must be left unmodified, and
                    // it will be replaced by the number of minutes remaining
                    // in the string "N hours M minutes remaining"
                    let minutes = ni18n_f(
                        "{} minute",
                        "{} minutes",
                        remaining_min % 60,
                        &[&(remaining_min % 60).to_string()],
                    );

                    // Translators: `{hours}` and `{minutes}` must be left
                    // unmodified, and they will be replaced by number of
                    // hours and by the translated number of minutes
                    // remaining, respectively
                    ni18n_k(
                        "{hours} hour {minutes} remaining",
                        "{hours} hours {minutes} remaining",
                        remaining_hrs,
                        &[("hours", &remaining_hrs.to_string()), ("minutes", &minutes)],
                    )
                } else {
                    ni18n_f(
                        // Translators: the '{}' must be left unmodified, and
                        // it will be replaced by the number of minutes remaining
                        // in the queue
                        "{} minute remaining",
                        "{} minutes remaining",
                        remaining_min,
                        &[&remaining_min.to_string()],
                    )
                };

                self.imp()
                    .queue_view
                    .queue_length_label()
                    .set_label(&remaining_str);
                self.imp()
                    .queue_view
                    .queue_length_label()
                    .set_visible(true);
            } else {
                self.imp()
                    .queue_view
                    .queue_length_label()
                    .set_visible(false);
            }
        }
    }

    fn scroll_queue_to_song(&self) {
        let queue_list_view = self.imp().queue_view.queue_list_view();
        if let Some(player) = self.player() {
            if let Some(current_idx) = player.queue().current_song_index() {
                debug!("Scrolling queue to {}", current_idx);
                queue_list_view
                    .upcast_ref::<gtk::Widget>()
                    .activate_action("list.scroll-to-item", Some(&current_idx.to_variant()))
                    .expect("Failed to activate action");
            }
        }
    }

    fn setup_provider(&self) {
        let imp = self.imp();
        if let Some(display) = gdk::Display::default() {
            gtk::style_context_add_provider_for_display(&display, &imp.provider, 400);
        }
    }

    fn remove_provider(&self) {
        if let Some(display) = gdk::Display::default() {
            gtk::style_context_remove_provider_for_display(&display, &self.imp().provider);
        }
    }

    fn update_style(&self, song: Option<&Song>) {
        let imp = self.imp();

        if !imp.settings.boolean("enable-recoloring") {
            imp.provider.load_from_string("");
            imp.main_stack.remove_css_class("main-window");
            return;
        }

        if let Some(song) = song {
            if let Some(bg_colors) = song.cover_palette() {
                let mut css = String::new();

                css.push_str(":root {");

                let n_colors = bg_colors.len();
                for (i, color) in bg_colors.iter().enumerate().take(n_colors) {
                    let s = format!("--background-color-{}: {};", i, color);
                    css.push_str(&s);
                }

                for i in n_colors + 1 - 1..5 {
                    css.push_str(&format!(
                        "--background-color-{}: var(--window-bg-color);",
                        i
                    ));
                }

                css.push_str("}");

                imp.provider.load_from_string(&css);
                if !imp.main_stack.has_css_class("main-window") {
                    imp.main_stack.add_css_class("main-window");
                }

                self.action_set_enabled("win.enable-recoloring", true);

                return;
            }
        }

        imp.provider.load_from_string("");
        imp.main_stack.remove_css_class("main-window");
        self.action_set_enabled("win.enable-recoloring", false);
    }

    fn update_title(&self, song: Option<&Song>) {
        if let Some(song) = song {
            self.set_title(Some(&format!("{} - {}", song.artist(), song.title())));
        } else {
            self.set_title(Some("Gumdrop"));
        }
    }

    fn update_selected_count(&self) {
        if let Some(player) = self.player() {
            let queue = player.queue();
            let n_selected = queue.n_selected_songs();

            let selected_str = if n_selected == 0 {
                i18n("No song selected")
            } else {
                ni18n_f(
                    // Translators: The '{}' must be left unmodified, and
                    // it is expanded to the number of songs selected
                    "{} song selected",
                    "{} songs selected",
                    n_selected,
                    &[&n_selected.to_string()],
                )
            };

            self.imp()
                .queue_view
                .queue_selected_label()
                .set_label(&selected_str);
        }
    }

    pub fn open_files(&self, files: &[gio::File]) {
        if files.is_empty() {
            self.add_toast(i18n("Unable to access files"));
            return;
        }

        let model = gio::ListStore::new::<gio::File>();
        for f in files {
            model.append(f);
        }
        self.add_files_to_queue(model.upcast_ref::<gio::ListModel>());
    }

    pub fn remove_song(&self, song: &Song) {
        if let Some(p) = self.player() {
            p.remove_song(song);
        }
        self.update_selected_count();
        self.update_queue_time();
    }

    pub fn add_toast(&self, msg: String) {
        let toast = adw::Toast::new(&msg);
        self.imp().toast_overlay.add_toast(toast);
    }

    pub fn add_skip_to_toast(&self, msg: String, button: String, pos: u32) {
        let toast = adw::Toast::new(&msg);
        toast.set_button_label(Some(&button));
        toast.set_action_name(Some("win.skip-to"));
        toast.set_action_target_value(Some(&pos.to_variant()));
        self.imp().toast_overlay.add_toast(toast);
    }

    async fn open_song_directory(&self) {
        if let Some(player) = self.player() {
            let state = player.state();

            if let Some(song) = state.current_song() {
                let file = song.file();

                match file
                    .query_info_future(
                        &ATTRIBUTE_HOST_PATH,
                        gio::FileQueryInfoFlags::NONE,
                        glib::Priority::DEFAULT,
                    )
                    .await
                {
                    Err(err) => debug!("Unable to get host-path attribute: {err}"),
                    Ok(info) => {
                        let host_path = info
                             .attribute_as_string(&ATTRIBUTE_HOST_PATH)
                             .and_then(|x| PathBuf::from_str(x.as_str()).ok());

                        if let Some(path) = host_path.or_else(|| file.path()) {
                            let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(path)));
                            match launcher
                                .open_containing_folder_future(Some(
                                    self.upcast_ref::<gtk::Window>(),
                                ))
                                .await
                            {
                                Err(_e) => self.add_toast(i18n("Unable to open folder")),
                                Ok(()) => {}
                            }
                        }
                    }
                }
            }
        }
    }

    pub fn switch_mode(&self, mode: WindowMode) {
        let stack = self.imp().main_stack.get();
        match mode {
            WindowMode::InitialView => {
                stack.set_visible_child_name("initial-view");
                self.set_default_widget(Some(&self.imp().add_folder_button.get()));
            }
            WindowMode::MainView => {
                stack.set_visible_child_name("main-view");
                self.set_default_widget(Some(&self.imp().playback_control.play_button()));
            }
        };
    }

    pub fn set_replaygain(&self, replaygain: ReplayGainMode) {
        let imp = self.imp();

        if replaygain != imp.replaygain_mode.replace(replaygain) {
            if let Some(p) = self.player() {
                p.set_replaygain(replaygain);
            }
            self.imp()
                .settings
                .set_enum("replay-gain", replaygain.into())
                .expect("Unable to store setting");

            self.notify("replaygain-mode");
        }
    }

    pub fn replaygain(&self) -> ReplayGainMode {
        self.imp().replaygain_mode.get()
    }

    pub fn set_song_time(&self, elapsed: Option<u64>, remaining: Option<u64>) {
        if let Some(elapsed) = elapsed {
            self.imp()
                .elapsed_label
                .set_text(&utils::format_time(elapsed as i64));
        } else {
            self.imp().elapsed_label.set_text("0:00");
        }

        if let Some(remaining) = remaining {
            self.imp()
                .remaining_label
                .set_text(&utils::format_remaining_time(remaining as i64));
        } else {
            self.imp().remaining_label.set_text("0:00");
        }
    }

    pub fn set_song_position(&self, position: f64) {
        self.imp().waveform_view.set_position(position);
    }
}
