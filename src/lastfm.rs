// SPDX-FileCopyrightText: 2025  Hunter Wardlaw
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{collections::HashMap, sync::mpsc, sync::Mutex, thread};

use gtk::prelude::*;
use log::{debug, warn};
use once_cell::sync::Lazy;
use rustfm_scrobble_proxy::{Scrobble, Scrobbler};

use crate::{
    config::{APPLICATION_ID, LASTFM_API_KEY, LASTFM_API_SECRET},
    i18n::i18n,
    utils,
};

const KEYRING_LABEL: &str = "Gumdrop Last.fm session";

// Whether this build has a Last.fm API key and secret. Without them nobody
// can sign in. See the lastfm_api_key and lastfm_api_secret meson options
pub fn is_configured() -> bool {
    !LASTFM_API_KEY.is_empty() && !LASTFM_API_SECRET.is_empty()
}

// The connected Last.fm user if any
pub fn username() -> Option<String> {
    let username = utils::settings_manager().string("lastfm-username");
    if username.is_empty() {
        None
    } else {
        Some(username.to_string())
    }
}

// Signs in with a username and password and returns the session key.
// Blocking; call from a worker thread
pub fn sign_in(username: &str, password: &str) -> Result<String, String> {
    let mut scrobbler = Scrobbler::new(LASTFM_API_KEY, LASTFM_API_SECRET);
    scrobbler
        .authenticate_with_password(username, password)
        .map(|session| session.key)
        .map_err(|e| e.to_string())
}

// Saves a new session and starts scrobbling with it. The session still works
// until the app quits if the keyring is unavailable which is reported
pub async fn connect(username: &str, session_key: String) -> Result<(), String> {
    Client::global().set_session(Some(session_key.clone()));
    if let Err(e) = utils::settings_manager().set_string("lastfm-username", username) {
        warn!("Unable to save the Last.fm username: {}", e);
    }

    store_session_key(&session_key).await.map_err(|e| {
        warn!("Unable to save the Last.fm session in the keyring: {}", e);
        i18n("Connected, but the session could not be saved in the keyring, so you will need to connect again next time")
    })
}

// Stops scrobbling and forgets the session
pub async fn disconnect() {
    Client::global().set_session(None);
    if let Err(e) = utils::settings_manager().set_string("lastfm-username", "") {
        warn!("Unable to clear the Last.fm username: {}", e);
    }
    if let Err(e) = delete_session_key().await {
        warn!(
            "Unable to remove the Last.fm session from the keyring: {}",
            e
        );
    }
}

// Picks up the session saved by a previous run at startup
pub async fn restore() {
    if !is_configured() || username().is_none() {
        return;
    }

    match load_session_key().await {
        Ok(Some(key)) => {
            debug!("Restored the Last.fm session");
            Client::global().set_session(Some(key));
        }
        Ok(None) => warn!("No Last.fm session found in the keyring"),
        Err(e) => warn!("Unable to read the Last.fm session from the keyring: {}", e),
    }
}

fn keyring_attributes() -> HashMap<&'static str, &'static str> {
    HashMap::from([("application", APPLICATION_ID), ("service", "last.fm")])
}

async fn store_session_key(key: &str) -> oo7::Result<()> {
    let keyring = oo7::Keyring::new().await?;
    keyring
        .create_item(KEYRING_LABEL, &keyring_attributes(), key, true)
        .await
}

async fn load_session_key() -> oo7::Result<Option<String>> {
    let keyring = oo7::Keyring::new().await?;
    let items = keyring.search_items(&keyring_attributes()).await?;
    match items.first() {
        Some(item) => {
            let secret = item.secret().await?;
            Ok(String::from_utf8(secret.as_bytes().to_vec()).ok())
        }
        None => Ok(None),
    }
}

async fn delete_session_key() -> oo7::Result<()> {
    let keyring = oo7::Keyring::new().await?;
    keyring.delete(&keyring_attributes()).await
}

enum Message {
    Session(Option<String>),
    NowPlaying(Scrobble),
    Scrobble(Scrobble),
}

// Sends requests to the Last.fm worker thread
pub struct Client {
    sender: Mutex<mpsc::Sender<Message>>,
}

static CLIENT: Lazy<Client> = Lazy::new(Client::start);

impl Client {
    pub fn global() -> &'static Client {
        &CLIENT
    }

    fn start() -> Self {
        let (sender, receiver) = mpsc::channel();
        let res = thread::Builder::new()
            .name("lastfm".to_string())
            .spawn(move || run_worker(receiver));
        if let Err(e) = res {
            warn!("Unable to start the Last.fm thread: {}", e);
        }

        Self {
            sender: Mutex::new(sender),
        }
    }

    fn send(&self, message: Message) {
        if let Ok(sender) = self.sender.lock() {
            // Fails only if the worker thread is gone which was logged
            let _ = sender.send(message);
        }
    }

    pub fn set_session(&self, session_key: Option<String>) {
        self.send(Message::Session(session_key));
    }

    pub fn now_playing(&self, scrobble: Scrobble) {
        self.send(Message::NowPlaying(scrobble));
    }

    pub fn scrobble(&self, scrobble: Scrobble) {
        self.send(Message::Scrobble(scrobble));
    }
}

fn run_worker(receiver: mpsc::Receiver<Message>) {
    let mut scrobbler: Option<Scrobbler> = None;

    for message in receiver {
        match message {
            Message::Session(Some(key)) => {
                let mut s = Scrobbler::new(LASTFM_API_KEY, LASTFM_API_SECRET);
                s.authenticate_with_session_key(&key);
                scrobbler = Some(s);
            }
            Message::Session(None) => scrobbler = None,
            Message::NowPlaying(scrobble) => {
                if let Some(s) = &scrobbler {
                    match s.now_playing(&scrobble) {
                        Ok(_) => debug!("Last.fm now playing: {}", scrobble.track()),
                        Err(e) => warn!("Unable to update Last.fm now playing: {}", e),
                    }
                }
            }
            Message::Scrobble(scrobble) => {
                if let Some(s) = &scrobbler {
                    match s.scrobble(&scrobble) {
                        Ok(_) => debug!("Scrobbled to Last.fm: {}", scrobble.track()),
                        Err(e) => warn!("Unable to scrobble to Last.fm: {}", e),
                    }
                }
            }
        }
    }
}
