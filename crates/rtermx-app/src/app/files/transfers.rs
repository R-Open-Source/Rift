//! A browser owns its running job. The shared list keeps the last 32 results
//! independently of pane changes and of the short status message.
use super::view::pane_label;
use super::*;
mod view;
use chrono::Local;

use std::time::Instant;

const HISTORY_LIMIT: usize = 32;

pub(super) struct TransferRequest {
    pub(super) names: Vec<String>,
    pub(super) origin: String,
    pub(super) source_link: Option<Arc<rtermx_desktop::SshLink>>,
    pub(super) cut: Option<String>,
}

impl TransferRequest {
    pub(super) fn from_pane(source: &FilePane, entries: &[FileEntry]) -> Self {
        Self {
            names: entries.iter().map(|e| e.name.clone()).collect(),
            origin: format!("{}  {}", pane_label(source), source.current_path),
            source_link: source.file_link.clone(),
            cut: None,
        }
    }
}

impl FileUi {
    fn record(&mut self, job: TransferJob) {
        self.history.push_front(job);
        self.history.truncate(HISTORY_LIMIT);
    }
}

impl RtermxApp {
    /// Both terminal paths and pasteboard items resolve on the worker.
    pub(super) fn start_transfer(
        &mut self,
        to: Side,
        directory: String,
        request: TransferRequest,
        resolve: impl FnOnce(&AtomicBool) -> Result<TransferSource, ProtocolError> + Send + 'static,
        cx: &mut Context<Self>,
    ) -> bool {
        let TransferRequest {
            names,
            origin,
            source_link,
            cut,
        } = request;
        let Some(first) = names.first() else {
            return false;
        };
        let source_panes = if cut.is_some() {
            self.cut_source_panes()
        } else {
            Vec::new()
        };
        self.file_ui.next_job += 1;
        let job_id = self.file_ui.next_job;
        let Some(tab) = self.active_tab_mut() else {
            return false;
        };
        let tab_id = tab.id;
        let Some(browser) = tab.files_mut() else {
            return false;
        };
        if browser.transferring()
            || browser.panes[to].choose_server
            || browser.panes[to].loading.is_some()
        {
            return false;
        }
        let pane = &mut browser.panes[to];
        let destination = pane.fs.clone();
        let destination_link = pane.file_link.clone();
        let destination_generation = pane.generation;
        let previous_selection = pane.selection.clone();
        let arrivals = if pane.current_path == directory {
            names
                .iter()
                .filter_map(|name| {
                    transfer::child_path(destination.protocol(), &directory, name).ok()
                })
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        pane.received = None;
        pane.last_error = None;
        let progress = Arc::new(Mutex::new(Progress {
            route: Route::Negotiating,
            bytes: 0,
            total: 0,
            item: 1,
            items: names.len(),
            bytes_per_second: 0,
        }));
        let cancel = Arc::new(AtomicBool::new(false));
        let mut job = TransferJob {
            id: job_id,
            name: batch_label(first, names.len()),
            source: origin,
            destination: format!(
                "{}  {}",
                pane_label(pane),
                if directory.is_empty() {
                    "/"
                } else {
                    &directory
                }
            ),
            moving: cut.is_some(),
            started: Instant::now(),
            finished: None,
            progress: progress.clone(),
            cancel: cancel.clone(),
            result: None,
        };
        let operation = if job.moving {
            transfer::Operation::Move
        } else {
            transfer::Operation::Copy
        };
        browser.transfer = Some(job.clone());
        let dirty = self.pty_dirty.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    // Retain both control sockets through publication and move cleanup.
                    let _links = (source_link, destination_link);
                    if cancel.load(Ordering::Acquire) {
                        return Err("传输已取消".to_owned());
                    }
                    let (source, entries) = resolve(&cancel).map_err(|err| err.to_string())?;
                    operation
                        .run(
                            &*source,
                            &entries,
                            &*destination,
                            &directory,
                            &cancel,
                            |p| {
                                if let Ok(mut lock) = progress.lock() {
                                    *lock = p;
                                }
                                dirty.store(true, Ordering::Release);
                            },
                        )
                        .map_err(|err| err.to_string())
                })
                .await;
            let ok = result.is_ok();
            job.finished = Some(Local::now());
            if let Ok(done) = &result
                && let Ok(mut p) = job.progress.lock()
            {
                p.bytes_per_second =
                    (done.bytes as f64 / job.started.elapsed().as_secs_f64().max(0.001)) as u64;
            }
            job.result = Some(result);
            let _ = this.update(cx, |app, cx| {
                if let Some(token) = cut {
                    app.finish_cut(&token, ok, cx);
                }
                if let Some(detached) = app
                    .file_ui
                    .detached
                    .get_mut(&tab_id)
                    .filter(|j| j.id == job_id)
                {
                    *detached = job.clone();
                } else if let Some(browser) = app
                    .tabs
                    .iter_mut()
                    .find(|t| t.id == tab_id)
                    .and_then(WorkspaceTab::files_mut)
                    .filter(|b| b.transfer.as_ref().is_some_and(|j| j.id == job_id))
                {
                    browser.transfer = Some(job.clone());
                    let pane = &mut browser.panes[to];
                    if pane.generation == destination_generation {
                        if ok && pane.selection == previous_selection && !arrivals.is_empty() {
                            let first = arrivals[0].clone();
                            pane.select_paths(arrivals);
                            pane.received = Some(first);
                        }
                        app.refresh(tab_id, to, cx);
                    }
                }
                for (tab, side, generation) in source_panes {
                    if app
                        .tabs
                        .iter()
                        .find(|t| t.id == tab)
                        .and_then(WorkspaceTab::files)
                        .is_some_and(|b| b.panes[side].generation == generation)
                    {
                        app.refresh(tab, side, cx);
                    }
                }
                app.file_ui.record(job);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
        true
    }

    fn running_transfers(&self) -> impl Iterator<Item = &TransferJob> {
        self.tabs
            .iter()
            .filter_map(|t| t.files()?.transfer.as_ref())
            .chain(self.file_ui.detached.values())
            .filter(|j| j.result.is_none())
    }
}
