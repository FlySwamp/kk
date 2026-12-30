//! Live changes, pushed to every connected interface.

use serde::Serialize;
use tokio::sync::broadcast;
use utoipa::ToSchema;

use crate::storage::memory::Changes;

/// Something changed. Interfaces reload what they show; an event never carries all the data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// Some events were missed: reload everything on screen.
    Resync,
    /// An addon was added, changed, removed, broke down or works again.
    AddonsChanged,
    /// An account was connected, removed, refused or works again.
    AccountsChanged,
    SettingsChanged,
    /// My list or an opinion changed.
    LibraryChanged,
    /// A followed team changed, or something of sport that was late has arrived.
    SportChanged,
    /// A video of this title was started, left, finished, marked or forgotten.
    WatchingChanged {
        #[serde(rename = "title_type")]
        r#type: String,
        title_id: String,
    },
    /// Episodes of a series the user follows came out. Said once.
    NewEpisodes {
        #[serde(rename = "title_type")]
        r#type: String,
        title_id: String,
        /// The first of them.
        video_id: String,
        count: u32,
    },
    /// A newer answer replaced the one given from the cache: ask this route again.
    ContentUpdated {
        path: String,
    },
}

#[derive(Debug, Clone)]
pub struct Events {
    sender: broadcast::Sender<Event>,
    /// Counts the changes, for what is kept in memory.
    pub(crate) all: Changes,
    pub(crate) settings: Changes,
    /// What the user watched, listed or judged.
    pub(crate) doings: Changes,
    /// Everything at once.
    pub(crate) resyncs: Changes,
}

impl Default for Events {
    fn default() -> Self {
        Self {
            sender: broadcast::channel(256).0,
            all: Changes::default(),
            settings: Changes::default(),
            doings: Changes::default(),
            resyncs: Changes::default(),
        }
    }
}

impl Events {
    pub fn send(&self, event: Event) {
        match &event {
            Event::SettingsChanged => self.settings.add(),
            Event::WatchingChanged { .. } | Event::LibraryChanged => self.doings.add(),
            Event::Resync => {
                self.resyncs.add();
                self.doings.add();
            }
            _ => {}
        }
        self.all.add();
        // Nobody listening is fine.
        let _ = self.sender.send(event);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.sender.subscribe()
    }
}
