//! The rendered list requests exactly the channels it needs. Hidden groups,
//! the card view and other workspaces never retain a monitoring connection.
use super::*;
use rift_desktop::host_stats::{Reading, Source};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
};
use tokio::sync::{Semaphore, mpsc};

struct Watch {
    reading: Option<Reading>,
    _task: gpui::Task<()>,
}

pub(super) struct Meters {
    requested: RefCell<HashSet<Source>>,
    live: HashMap<Source, Watch>,
    parallel: Arc<Semaphore>,
}

impl Default for Meters {
    fn default() -> Self {
        Self {
            requested: RefCell::default(),
            live: HashMap::new(),
            parallel: Arc::new(Semaphore::new(4)),
        }
    }
}

impl Meters {
    fn read(&self, source: Source) -> Reading {
        let latest = self.live.get(&source).and_then(|w| w.reading);
        self.requested.borrow_mut().insert(source);
        latest.unwrap_or_default()
    }

    pub(super) fn sync(&mut self, cx: &mut Context<RiftApp>) {
        let requested = self.requested.take();
        self.live.retain(|source, _| requested.contains(source));
        for source in requested {
            if self.live.contains_key(&source) {
                continue;
            }
            let (tx, mut rx) = mpsc::channel(1);
            let background = cx.background_executor().clone();
            let target = source.clone();
            let limit = self.parallel.clone();
            let worker = cx.background_executor().spawn(async move {
                let mut sampler = None;
                loop {
                    let Ok(permit) = limit.acquire().await else {
                        return;
                    };
                    if tx.is_closed() {
                        return;
                    }
                    let Some(read) = sampler.get_or_insert_with(|| target.open()).as_mut() else {
                        return;
                    };
                    let value = read();
                    drop(permit);
                    if tx.send(value).await.is_err() || value.is_none() {
                        return;
                    }
                    background.timer(Duration::from_secs(5)).await;
                }
            });
            let key = source.clone();
            let task = cx.spawn(async move |this, cx| {
                // Drop both tasks together so no stale reading survives a reconnect.
                let _worker = worker;
                while let Some(value) = rx.recv().await {
                    if this
                        .update(cx, |app, cx| {
                            if let Some(watch) = app.ui.meters.live.get_mut(&key)
                                && watch.reading != value
                            {
                                watch.reading = value;
                                cx.notify();
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            });
            self.live.insert(
                source,
                Watch {
                    reading: None,
                    _task: task,
                },
            );
        }
    }
}

fn meter(
    profile: &str,
    (key, title, value): (&str, &str, Option<u8>),
    width: f32,
    p: ThemePalette,
) -> gpui::Div {
    let id = format!("host-{key}-{profile}");
    let color = match value {
        Some(95..) => p.danger,
        Some(80..) => p.warning,
        _ => p.accent,
    };
    let label = value.map_or_else(|| "—".to_owned(), |n| format!("{n}%"));
    let selector = format!("{id}-{label}");
    div()
        .debug_selector(move || id.clone())
        .flex()
        .flex_col()
        .flex_shrink_0()
        .w(px(width))
        .gap(px(5.))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .text_size(px(11.))
                .line_height(px(15.))
                .text_color(p.text_muted)
                .child(SharedString::from(title.to_owned()))
                .child(
                    div()
                        .debug_selector(move || selector.clone())
                        .text_color(if value.is_some() {
                            p.text_primary
                        } else {
                            p.text_muted
                        })
                        .font_weight(FontWeight::MEDIUM)
                        .child(label),
                ),
        )
        .child(
            div()
                .w_full()
                .h(px(3.))
                .rounded_full()
                .bg(p.text_muted.opacity(0.17))
                .when_some(value.filter(|v| *v > 0), |s, percent| {
                    s.child(
                        div()
                            .h_full()
                            .rounded_full()
                            .w(gpui::relative(percent as f32 / 100.))
                            .bg(color),
                    )
                }),
        )
}

impl RiftApp {
    pub(super) fn host_meters(
        &self,
        profile: &ConnectionProfile,
        width: f32,
        p: ThemePalette,
    ) -> Option<gpui::Div> {
        let source = match profile.kind() {
            ProtocolKind::LocalTerminal => Source::Local,
            #[cfg(unix)]
            ProtocolKind::Ssh => {
                let tab = &self.tabs[self.library_session(profile)?];
                Source::Ssh(tab.ssh_socket()?.to_owned())
            }
            _ => return None,
        };
        let remote = !matches!(source, Source::Local);
        // Reserve the name and menu first. Keep the meter columns aligned for
        // local and remote hosts, but never invent a local network round trip.
        let budget = (width - 286.).clamp(0., 556.);
        let gap = if budget >= 490. { 20. } else { 12. };
        let show_latency = remote || budget >= 408.;
        let net = if show_latency { 84. } else { 0. };
        let room = budget - net;
        let count = ((room / (68. + gap)).floor() as usize).min(4);
        if count == 0 && (!remote || budget < net) {
            return None;
        }
        let reading = self.ui.meters.read(source);
        let cpu = ("cpu", "CPU", reading.cpu);
        let gpu = ("gpu", "GPU", reading.gpu);
        let mem = ("memory", "内存", reading.memory);
        let disk = ("disk", "磁盘", reading.disk);
        let fields = if count == 4 {
            [cpu, gpu, mem, disk]
        } else {
            [cpu, mem, disk, gpu]
        };
        let cell = (room / count.max(1) as f32 - gap).min(98.);
        let mut row = div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(gap))
            .children(
                fields
                    .into_iter()
                    .take(count)
                    .map(|field| meter(&profile.id, field, cell, p)),
            );
        if show_latency {
            let mut last = div().w(px(net)).flex_shrink_0();
            if remote {
                let id = format!("host-latency-{}", profile.id);
                let color = match reading.latency.map(|t| t.as_millis()) {
                    Some(250..) => p.danger,
                    Some(100..) => p.warning,
                    Some(_) => p.success,
                    None => p.text_muted,
                };
                let label = match reading.latency.map(|t| t.as_millis()) {
                    None => "—".to_owned(),
                    Some(0) => "<1 ms".to_owned(),
                    Some(ms) => format!("{ms} ms"),
                };
                last = last
                    .debug_selector(move || id.clone())
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_size(px(11.))
                    .line_height(px(15.))
                    .text_color(p.text_muted)
                    .child("延迟")
                    .child(
                        div()
                            .text_color(color)
                            .font_weight(FontWeight::MEDIUM)
                            .child(label),
                    );
            }
            row = row.child(last);
        }
        Some(row)
    }
}
