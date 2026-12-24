// SPDX-FileCopyrightText: 2025  Hunter Wardlaw
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    cell::{Cell, RefCell},
    time::{SystemTime, UNIX_EPOCH},
};

use rustfm_scrobble_proxy::Scrobble;

use crate::{
    audio::{Controller, PlaybackState, RepeatMode, Song},
    lastfm,
};

const MIN_DURATION: u64 = 30;
const MAX_PLAYED: u64 = 4 * 60;
const MAX_POSITION_STEP: u64 = 2;

#[derive(Debug)]
struct Track {
    artist: String,
    title: String,
    album: String,
    duration: u64,
}

impl Track {
    // Songs without an artist or a title can't be submitted
    fn from_song(song: &Song) -> Option<Self> {
        let (artist, title, album) = song.tags();
        Some(Self {
            artist: artist?,
            title: title?,
            album: album.unwrap_or_default(),
            duration: song.duration(),
        })
    }

    fn scrobble(&self) -> Scrobble {
        Scrobble::new(&self.artist, &self.title, Some(&self.album))
    }
}

#[derive(Debug, Default)]
pub struct LastfmController {
    track: RefCell<Option<Track>>,
    playing: Cell<bool>,
    started_at: Cell<Option<u64>>,
    played: Cell<u64>,
    last_position: Cell<u64>,
    scrobbled: Cell<bool>,
}

impl LastfmController {
    pub fn new() -> Self {
        Self::default()
    }

    fn now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or_default()
    }

    fn maybe_scrobble(&self) {
        if self.scrobbled.get() {
            return;
        }

        let track = self.track.borrow();
        let Some(track) = track.as_ref() else {
            return;
        };

        if track.duration <= MIN_DURATION {
            return;
        }

        let threshold = u64::min(track.duration / 2, MAX_PLAYED);
        if self.played.get() < threshold {
            return;
        }

        self.scrobbled.set(true);

        let mut scrobble = track.scrobble();
        scrobble.with_timestamp(self.started_at.get().unwrap_or_else(Self::now));
        lastfm::Client::global().scrobble(scrobble);
    }

    fn announce(&self) {
        if let Some(track) = self.track.borrow().as_ref() {
            if self.started_at.get().is_none() {
                self.started_at.set(Some(Self::now()));
            }
            lastfm::Client::global().now_playing(track.scrobble());
        }
    }
}

impl Controller for LastfmController {
    fn set_playback_state(&self, state: &PlaybackState) {
        let playing = *state == PlaybackState::Playing;
        let was_playing = self.playing.replace(playing);

        // Announce the track whenever playback starts or resumes since Last.fm
        // expires the now playing status after the track's duration
        if playing && !was_playing {
            self.announce();
        }
    }

    fn set_song(&self, song: &Song) {
        self.track.replace(Track::from_song(song));
        self.started_at.set(None);
        self.played.set(0);
        self.last_position.set(0);
        self.scrobbled.set(false);

        // The player pauses before switching songs and resumes afterwards so
        // clearing this makes the resume announce the new track
        self.playing.set(false);
    }

    fn refresh_song(&self, song: &Song) {
        self.track.replace(Track::from_song(song));
        if self.playing.get() {
            self.announce();
        }
    }

    fn set_position(&self, position: u64, notify: bool) {
        let last = self.last_position.replace(position);

        // Seeks don't count as listening time
        if notify || !self.playing.get() || position <= last {
            return;
        }

        let step = position - last;
        if step <= MAX_POSITION_STEP {
            self.played.set(self.played.get() + step);
            self.maybe_scrobble();
        }
    }

    fn set_repeat_mode(&self, _mode: RepeatMode) {}
    fn set_volume(&self, _volume: f64) {}
}

