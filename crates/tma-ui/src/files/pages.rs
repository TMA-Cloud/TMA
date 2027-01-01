//! Reading a listing: from its start, over as many requests as it takes, then page by page.
//! One read runs at a time; a change made meanwhile is read right after it.

use std::collections::BTreeSet;

use tma_client::{ApiResult, Client, ListQuery, Listing, View};

use super::{Browser, Place, is_shared};
use crate::app::{App, Prefs};
use crate::tasks::Tasks;

/// What the first look at a place asks for.
pub(super) const PAGE: u32 = 200;
/// The most the server gives in one answer.
const MOST: u32 = 500;
/// How far down a folder one item is looked for.
const FIND_WITHIN: usize = 5000;

/// The first `want` items or a page, whichever is more, so a refresh is as long as the list
/// it replaces; and on until `find` is among them.
async fn read(
    client: &Client,
    view: &View,
    mut query: ListQuery,
    want: usize,
    find: Option<&str>,
) -> ApiResult<Listing> {
    query.limit = Some(if find.is_some() { MOST } else { (want as u32).clamp(PAGE, MOST) });
    let mut list = client.list(view, &query).await?;
    loop {
        let found = find.is_none_or(|id| list.files.iter().any(|i| i.id == id));
        if list.files.len() >= want && (found || list.files.len() >= FIND_WITHIN) {
            return Ok(list);
        }
        let Some(cursor) = list.next_cursor.take() else { return Ok(list) };
        query.cursor = Some(cursor);
        let page = client.list(view, &query).await?;
        list.files.extend(page.files);
        list.next_cursor = page.next_cursor;
    }
}

impl Browser {
    /// Fetch the first page, or as much as is shown now, instead of what is being read.
    pub fn load(&mut self, tasks: &Tasks, client: &Client, generation: u64, prefs: &Prefs) {
        self.request += 1;
        (self.loading, self.loading_more, self.again) = (true, false, false);
        // After a failure nothing is known to be empty: it shows as loading, not as an empty folder.
        self.loaded &= self.error.take().is_none() || !self.items.is_empty();
        let request = self.request;
        let client = client.clone();
        let landed = move |app: &mut App, result| landed(app, generation, request, result, false);
        match (self.view(), &self.place) {
            (Some(view), _) => {
                let query = self.query(prefs, None);
                let find = self.reveal.as_ref().filter(|r| r.far).map(|r| r.id.clone());
                let want = self.items.len();
                tasks.run(async move { read(&client, &view, query, want, find.as_deref()).await }, landed);
            }
            (None, Place::Search(q)) => {
                let q = q.clone();
                let search =
                    async move { client.search(&q, 200).await.map(|files| Listing { files, next_cursor: None }) };
                tasks.run(search, landed);
            }
            (None, _) => {}
        }
    }

    /// Load it again after a change elsewhere, keeping the selection. A read that is running ends
    /// first: a long list would never get to its end if every change began it anew.
    pub fn reload(&mut self, tasks: &Tasks, client: &Client, generation: u64, prefs: &Prefs) {
        if self.loading || self.loading_more {
            self.again = true;
        } else {
            self.load(tasks, client, generation, prefs);
        }
    }

    pub fn load_more(&mut self, tasks: &Tasks, client: &Client, generation: u64, prefs: &Prefs) {
        let (Some(view), Some(cursor)) = (self.view(), self.cursor.clone()) else { return };
        if self.loading_more || self.loading {
            return;
        }
        self.loading_more = true;
        let request = self.request;
        let query = self.query(prefs, Some(cursor));
        let client = client.clone();
        tasks.run(async move { client.list(&view, &query).await }, move |app: &mut App, result| {
            landed(app, generation, request, result, true)
        });
    }

    /// Take a read of the listing from its start.
    fn replace(&mut self, files: Vec<tma_core::api::FileItem>) {
        self.items = files;
        for item in self.items.iter().filter(|i| i.is_folder()) {
            if is_shared(item) {
                self.shared_folders.insert(item.id.clone());
            } else {
                self.shared_folders.remove(&item.id);
            }
        }
        let ids: BTreeSet<String> = self.items.iter().map(|i| i.id.clone()).collect();
        self.selected.retain(|id| ids.contains(id));
        // One look at the first read; a later one must not select it out of nowhere.
        self.reveal_item(false);
        self.reveal = None;
    }
}

fn landed(app: &mut App, generation: u64, request: u64, result: ApiResult<Listing>, append: bool) {
    let prefs = app.prefs.clone();
    let Some(main) = app.main_mut(generation) else { return };
    let browser = &mut main.browser;
    if browser.request != request {
        return;
    }
    (browser.loading, browser.loading_more) = (false, false);
    // After the usual pause, in which the end of the list can ask for its next page.
    if std::mem::take(&mut browser.again) || main.changed_at.is_some() {
        (main.changed_at, main.change_pending) = (None, true);
    }
    browser.loaded = true;
    match result {
        Ok(page) => {
            if append {
                browser.items.extend(page.files);
            } else {
                browser.replace(page.files);
            }
            browser.cursor = page.next_cursor;
            browser.more_failed = false;
            let key = browser.cache_key(&prefs);
            browser.cache.put(key, browser.items.clone(), browser.cursor.clone());
        }
        Err(err) => {
            browser.more_failed = append;
            if !append {
                browser.error = Some(err.message.clone());
            } else if !err.is_unauthorized() {
                // Its row says so; on a phone a notice would lie over the button there.
                return;
            }
            app.fail(generation, &err);
        }
    }
}
