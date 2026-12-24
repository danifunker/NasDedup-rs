//! The files of the NAS and of every computer in this app: from the copy of the hub's index that
//! `link` keeps beside this computer's own. The pages are the same; they read another database.
//!
//! The copy comes by itself. A line to the hub is held while the app is open, and the hub
//! says when there is something new.

use super::{AppController, AppEffect, PathNaming, PathStyle};
use crate::link::{LinkAction, Watched};
use crate::{share, Controller};

/// How long to wait before calling again, in seconds.
const AGAIN: u64 = 60;
const REFUSED: u64 = 15 * 60;

impl AppController {
    pub(super) fn has_copy(&self) -> bool {
        !self.viewer && self.hub.is_some() && share::current(&self.db).is_some()
    }

    /// Show every computer's files, or only this one's again.
    pub(super) fn show_everywhere(&mut self, on: bool) {
        let copy = share::current(&self.db).map(|(path, _)| path);
        let now = copy.filter(|_| on && !self.viewer);
        if now == self.everywhere {
            return;
        }
        let host = self.hub.as_deref().unwrap_or_default();
        self.naming = match &now {
            None => PathNaming::default(),
            Some(_) => PathNaming {
                style: match cfg!(windows) {
                    true => PathStyle::Windows,
                    false => PathStyle::Mac,
                },
                server: host.rsplit_once(':').map_or(host, |(h, _)| h).to_string(),
            },
        };
        // What is selected and sorted out is in the other index.
        self.selected.clear();
        self.sorting = Default::default();
        self.problems_of = None;
        self.found = None;
        self.show.look_at(now.clone());
        self.everywhere = now;
        self.reload();
    }

    /// Hold a line to the hub, after so many seconds.
    pub(super) fn keep_watch(&mut self, seconds: u64) {
        if self.hub.is_some() && !self.viewer && !self.closing && !self.watching {
            self.watching = true;
            self.link.apply(LinkAction::Watch(seconds));
        }
    }

    pub(super) fn copy_came(&mut self, what: Watched) -> Vec<AppEffect> {
        self.watching = false;
        match what {
            Watched::News => {
                self.keep_watch(0);
                if self.everywhere.is_some() {
                    self.show_everywhere(true);
                }
            }
            Watched::NotForYou => {
                self.show_everywhere(false);
                self.keep_watch(REFUSED);
            }
            // The NAS is off, or its other version will be told of by the next sync.
            Watched::NotNow(_) => self.keep_watch(AGAIN),
        }
        vec![AppEffect::Redraw]
    }
}
