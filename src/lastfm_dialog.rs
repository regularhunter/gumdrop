// SPDX-FileCopyrightText: 2025  Hunter Wardlaw
// SPDX-License-Identifier: GPL-3.0-or-later

use adw::{prelude::*, subclass::prelude::*};
use glib::clone;
use gtk::{gio, glib, CompositeTemplate};
use log::warn;

use crate::{
    i18n::{i18n, i18n_f},
    lastfm,
};

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/org/gnome/Gumdrop/lastfm-dialog.ui")]
    pub struct LastfmDialog {
        #[template_child]
        pub stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub username_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub password_row: TemplateChild<adw::PasswordEntryRow>,
        #[template_child]
        pub error_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub connect_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub connected_page: TemplateChild<adw::StatusPage>,
        #[template_child]
        pub warning_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub disconnect_button: TemplateChild<gtk::Button>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for LastfmDialog {
        const NAME: &'static str = "GumdropLastfmDialog";
        type Type = super::LastfmDialog;
        type ParentType = adw::Dialog;

        fn class_init(klass: &mut Self::Class) {
            Self::bind_template(klass);
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for LastfmDialog {
        fn constructed(&self) {
            self.parent_constructed();

            self.obj().setup_widgets();
            self.obj().update_page();
        }
    }

    impl WidgetImpl for LastfmDialog {}
    impl AdwDialogImpl for LastfmDialog {}
}

glib::wrapper! {
    pub struct LastfmDialog(ObjectSubclass<imp::LastfmDialog>)
        @extends adw::Dialog, gtk::Widget,
        @implements gio::ActionGroup, gio::ActionMap, gtk::Accessible,
                    gtk::Buildable, gtk::ConstraintTarget;
}

impl Default for LastfmDialog {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl LastfmDialog {
    pub fn new() -> Self {
        Self::default()
    }

    fn setup_widgets(&self) {
        let imp = self.imp();

        imp.connect_button.connect_clicked(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.connect()
        ));

        // Enter moves from the username to the password then signs in
        imp.username_row.connect_entry_activated(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                this.imp().password_row.grab_focus();
            }
        ));
        imp.password_row.connect_entry_activated(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.connect()
        ));

        for row in [
            imp.username_row.upcast_ref::<gtk::Editable>(),
            imp.password_row.upcast_ref::<gtk::Editable>(),
        ] {
            row.connect_changed(clone!(
                #[weak(rename_to = this)]
                self,
                move |_| this.update_connect_button()
            ));
        }

        imp.disconnect_button.connect_clicked(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                glib::spawn_future_local(clone!(
                    #[weak]
                    this,
                    async move { this.disconnect().await }
                ));
            }
        ));
    }

    // Shows the sign-in form or the connected account
    fn update_page(&self) {
        let imp = self.imp();

        if !lastfm::is_configured() {
            imp.stack.set_visible_child_name("unavailable");
            return;
        }

        match lastfm::username() {
            Some(username) => {
                imp.connected_page.set_description(Some(&i18n_f(
                    // Translators: the `{}` must be left unmodified;
                    // it will be expanded to the Last.fm username
                    "Scrobbling as {}",
                    &[&username],
                )));
                imp.stack.set_visible_child_name("connected");
            }
            None => {
                imp.password_row.set_text("");
                imp.warning_label.set_visible(false);
                self.update_connect_button();
                imp.stack.set_visible_child_name("sign-in");
            }
        }
    }

    fn update_connect_button(&self) {
        let imp = self.imp();
        let filled =
            !imp.username_row.text().trim().is_empty() && !imp.password_row.text().is_empty();
        imp.connect_button.set_sensitive(filled);
    }

    fn set_busy(&self, busy: bool) {
        let imp = self.imp();
        imp.username_row.set_sensitive(!busy);
        imp.password_row.set_sensitive(!busy);
        imp.connect_button.set_label(&if busy {
            i18n("Connecting…")
        } else {
            i18n("_Connect")
        });
        if busy {
            imp.connect_button.set_sensitive(false);
        } else {
            self.update_connect_button();
        }
    }

    fn show_error(&self, message: Option<&str>) {
        let label = &self.imp().error_label;
        label.set_label(message.unwrap_or_default());
        label.set_visible(message.is_some());
    }

    fn connect(&self) {
        let imp = self.imp();
        let username = imp.username_row.text().trim().to_string();
        let password = imp.password_row.text().to_string();
        if username.is_empty() || password.is_empty() || !imp.connect_button.is_sensitive() {
            return;
        }

        self.show_error(None);
        self.set_busy(true);

        glib::spawn_future_local(clone!(
            #[weak(rename_to = this)]
            self,
            async move {
                let name = username.clone();
                let res = gio::spawn_blocking(move || lastfm::sign_in(&name, &password)).await;
                this.set_busy(false);

                let session_key = match res {
                    Ok(Ok(key)) => key,
                    Ok(Err(e)) => {
                        warn!("Unable to sign in to Last.fm: {}", e);
                        this.show_error(Some(&i18n_f(
                            // Translators: the `{}` must be left unmodified;
                            // it will be expanded to the error from Last.fm
                            "Unable to sign in: {}",
                            &[&e],
                        )));
                        return;
                    }
                    Err(_) => {
                        this.show_error(Some(&i18n("Unable to sign in")));
                        return;
                    }
                };

                let saved = lastfm::connect(&username, session_key).await;
                this.update_page();
                if let Err(warning) = saved {
                    let label = &this.imp().warning_label;
                    label.set_label(&warning);
                    label.set_visible(true);
                }
            }
        ));
    }

    async fn disconnect(&self) {
        self.imp().disconnect_button.set_sensitive(false);
        lastfm::disconnect().await;
        self.imp().disconnect_button.set_sensitive(true);
        self.update_page();
    }
}
