//! Compact hardware labels in list view. Rendering only reads cached metadata.
use super::*;
use rift_core::HostHardware;

fn compact(key: &str, value: &str) -> String {
    match key {
        "cpu" => {
            let cpu = value
                .split(" @ ")
                .next()
                .unwrap_or(value)
                .trim_end_matches(" CPU")
                .replace("(R)", "")
                .replace("(TM)", "")
                .replace("(tm)", "");
            let cpu = cpu
                .strip_suffix("-Core Processor")
                .and_then(|s| s.rsplit_once(' '))
                .map(|(model, _)| model)
                .unwrap_or(&cpu);
            cpu.strip_prefix("Intel Xeon ")
                .map_or_else(|| cpu.to_owned(), |model| format!("Xeon {model}"))
        }
        "gpu" => value
            .replace("NVIDIA GeForce ", "")
            .replace("NVIDIA Corporation ", "")
            .replace("AMD Radeon ", "Radeon "),
        "disk" => value
            .replace("APPLE SSD AP", "AP")
            .replace("Samsung SSD ", "Samsung "),
        _ => value.to_owned(),
    }
}

fn field(
    profile: &str,
    key: &str,
    title: &'static str,
    value: &str,
    width: f32,
    p: ThemePalette,
) -> gpui::Stateful<gpui::Div> {
    let shown = if value.is_empty() {
        "—".to_owned()
    } else {
        compact(key, value)
    };
    let id = format!("host-{key}-{profile}");
    let selector = format!("{id}-{shown}");
    let clipped = shown != value
        || shown
            .chars()
            .map(|c| if c.is_ascii() { 7. } else { 12. })
            .sum::<f32>()
            > width;
    library::element(id)
        .flex()
        .flex_col()
        .flex_shrink_0()
        .w(px(width))
        .gap(px(1.))
        .child(
            div()
                .text_size(px(10.))
                .line_height(px(14.))
                .text_color(p.text_muted)
                .child(title),
        )
        .child(
            div()
                .debug_selector(move || selector.clone())
                .truncate()
                .text_size(px(12.))
                .line_height(px(17.))
                .text_color(if value.is_empty() {
                    p.text_muted
                } else {
                    p.text_primary
                })
                .child(shown),
        )
        .when(clipped && !value.is_empty(), |s| {
            s.tooltip(hint(value.to_owned(), p))
        })
}

impl RiftApp {
    pub(super) fn ensure_local_hardware(&mut self, cx: &mut Context<Self>) {
        if self.ui.local_hardware.is_some()
            || self.active_tab().is_some()
            || self.showing_credentials()
            || self.showing_devices()
            || !self.settings.settings().connection_list_view
            || !self
                .store
                .profiles()
                .iter()
                .any(|p| p.kind() == ProtocolKind::LocalTerminal)
        {
            return;
        }
        // Reserve the slot before scheduling the work, including during redraws.
        self.ui.local_hardware = Some(HostHardware::default());
        cx.spawn(async move |this, cx| {
            let device = cx
                .background_executor()
                .spawn(async { rift_desktop::host_hardware::local().clone() })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.ui.local_hardware = Some(device);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn host_details(
        &self,
        profile: &ConnectionProfile,
        width: f32,
        p: ThemePalette,
    ) -> Option<gpui::Div> {
        let (device, rtt) = match profile.kind() {
            ProtocolKind::LocalTerminal => (self.ui.local_hardware.as_ref()?, None),
            ProtocolKind::Ssh => {
                let key = systems::destination(profile)?;
                let device = self.settings.settings().ssh_hardware.get(&key)?;
                let rtt = self
                    .library_session(profile)
                    .and_then(|i| self.ui.systems.get(&self.tabs[i].id))
                    .and_then(|s| s.initial_rtt);
                (device, rtt)
            }
            _ => return None,
        };
        let budget = (width - 282.).min(760.);
        if budget < 138. {
            return None;
        }
        let network = budget >= 470.;
        let room = budget - if network { 76. } else { 0. };
        let cpu = ("cpu", "CPU", &device.cpu, 1.20);
        let gpu = ("gpu", "GPU", &device.gpu, 1.12);
        let memory = ("memory", "内存", &device.memory, 0.92);
        let disk = ("disk", "系统盘", &device.disk, 1.28);
        let fields = if room >= 455. {
            vec![cpu, gpu, memory, disk]
        } else if room >= 333. {
            vec![cpu, gpu, memory]
        } else if room >= 231. {
            vec![cpu, memory]
        } else {
            vec![cpu]
        };
        let unit = (room - 14. * fields.len() as f32) / fields.iter().map(|f| f.3).sum::<f32>();
        let mut row = div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(14.))
            .children(fields.into_iter().map(|(key, title, value, weight)| {
                field(&profile.id, key, title, value, unit * weight, p)
            }));
        if network {
            let mut last = div().flex_shrink_0().w(px(76.));
            if let Some(delay) = rtt {
                let value = match delay.as_millis() {
                    0 => "<1 ms".to_owned(),
                    ms => format!("{ms} ms"),
                };
                last = last.child(field(&profile.id, "latency", "首次延迟", &value, 76., p));
            }
            row = row.child(last);
        }
        Some(row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn abbreviations_retain_the_product_number() {
        assert_eq!(
            compact("cpu", "Intel(R) Xeon(R) Gold 6338 CPU @ 2.00GHz"),
            "Xeon Gold 6338"
        );
        assert_eq!(
            compact("cpu", "AMD Ryzen 9 9950X 16-Core Processor"),
            "AMD Ryzen 9 9950X"
        );
        assert_eq!(compact("gpu", "NVIDIA GeForce RTX 4090 ×2"), "RTX 4090 ×2");
        assert_eq!(
            compact("disk", "APPLE SSD AP1024Z · 1 TB"),
            "AP1024Z · 1 TB"
        );
    }
}
