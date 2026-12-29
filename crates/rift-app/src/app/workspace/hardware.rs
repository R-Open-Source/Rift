//! The list reads local display hints only. It never starts a remote probe.
use super::*;
use rift_core::HostHardware;
use rift_desktop::host_system::HostSystem;

struct Detail {
    key: &'static str,
    icon: Icon,
    label: String,
    hint: Option<String>,
}

// Only the vendor is replaced by its monochrome mark. Series and model stay readable.
fn vendor(model: &str, gpu: bool) -> (Icon, &str) {
    let mut parts = model.splitn(2, ' ');
    let first = parts.next().unwrap_or_default();
    let tail = parts.next().unwrap_or_default();
    let tail = tail.strip_prefix("Corporation ").unwrap_or(tail);
    match first.to_ascii_lowercase().as_str() {
        "apple" => (Icon::System(HostSystem::Mac), tail),
        "amd" => (Icon::Amd, tail),
        "intel" => (Icon::Intel, tail),
        "nvidia" => (Icon::Nvidia, tail),
        "qualcomm" => (Icon::Qualcomm, tail),
        "arm" => (Icon::Arm, tail),
        "ryzen" | "epyc" | "threadripper" | "radeon" | "instinct" => (Icon::Amd, model),
        "core" | "xeon" | "pentium" | "celeron" | "atom" | "arc" | "iris" | "uhd" => {
            (Icon::Intel, model)
        }
        "geforce" | "rtx" | "gtx" | "tesla" | "quadro" => (Icon::Nvidia, model),
        "snapdragon" | "adreno" => (Icon::Qualcomm, model),
        _ if gpu => (Icon::Graphics, model),
        _ => (Icon::Cpu, model),
    }
}

impl Detail {
    fn new(key: &'static str, icon: Icon, label: String) -> Self {
        Self {
            key,
            icon,
            label,
            hint: None,
        }
    }

    fn processor(value: &str, gpu: bool) -> Self {
        let cleaned = value
            .split(" @ ")
            .next()
            .unwrap_or(value)
            .trim_end_matches(" CPU")
            .replace("(R)", "")
            .replace("(TM)", "")
            .replace("(tm)", "")
            .replace(['®', '™'], "");
        let model = if gpu {
            cleaned.as_str()
        } else {
            let cpu = cleaned.split(" with Radeon ").next().unwrap_or(&cleaned);
            let cpu = cpu
                .strip_suffix("-Core Processor")
                .and_then(|s| s.rsplit_once(' '))
                .map_or(cpu, |(model, _)| model);
            cpu.split_once(" Gen ")
                .filter(|(_, s)| s.starts_with("Intel "))
                .map_or(cpu, |(_, s)| s)
        };
        let (icon, model) = vendor(model, gpu);
        let model = model
            .strip_prefix("Xeon CPU ")
            .map(|s| format!("Xeon {s}"))
            .unwrap_or_else(|| model.to_string());
        let label = if let Some(n) = model.strip_suffix(" 核集成图形") {
            format!("{n} 核 GPU")
        } else {
            model.to_owned()
        };
        Self {
            key: if gpu { "gpu" } else { "cpu" },
            icon,
            label,
            hint: Some(value.to_owned()),
        }
    }

    fn icon_size(&self) -> f32 {
        match self.icon {
            Icon::Intel | Icon::Arm => 24.,
            Icon::Nvidia => 19.,
            Icon::Amd => 14.,
            _ => 16.,
        }
    }

    fn draw(self, profile: &str, palette: ThemePalette) -> gpui::Stateful<gpui::Div> {
        let id = format!("host-{}-{profile}", self.key);
        let selector = format!("{id}-{}", self.label);
        let icon = self
            .icon
            .draw(self.icon_size(), palette.text_secondary)
            .h(px(16.));
        let elastic = matches!(self.key, "cpu" | "gpu");
        library::element(id)
            .flex()
            .items_center()
            .min_w(px(0.))
            .gap(px(6.))
            .when(!elastic, |e| e.flex_shrink_0())
            .when(elastic, |e| e.max_w(px(212.)))
            .child(icon)
            .child(
                div()
                    .debug_selector(move || selector.clone())
                    .min_w(px(0.))
                    .truncate()
                    .text_size(px(11.))
                    .line_height(px(18.))
                    .text_color(palette.text_secondary)
                    .child(self.label),
            )
            .when_some(self.hint, |e, text| e.tooltip(hint(text, palette)))
    }
}

fn disk_capacity(bytes: u64) -> String {
    if bytes == 0 {
        return String::new();
    }
    let mut n = bytes as f64;
    let mut unit = "B";
    for suffix in ["KB", "MB", "GB", "TB", "PB", "EB"] {
        if n < 1000. {
            break;
        }
        n /= 1000.;
        unit = suffix;
    }
    let size = if n >= 100. {
        format!("{n:.0}")
    } else {
        format!("{n:.1}")
    };
    format!(" {} {unit}", size.trim_end_matches(".0"))
}

fn drive_label(disks: &rift_core::HostDrives) -> String {
    let mut details = Vec::new();
    for (name, count, bytes) in [
        ("SSD", disks.ssd, disks.ssd_bytes),
        ("HDD", disks.hdd, disks.hdd_bytes),
        ("未知", disks.unknown, disks.unknown_bytes),
    ] {
        if count == 0 {
            continue;
        }
        let capacity = disk_capacity(bytes);
        if name == "未知" && details.is_empty() {
            details.push(format!("{count} 块{capacity}"));
        } else {
            details.push(if capacity.is_empty() {
                format!("{name} ×{count}")
            } else {
                format!("{name} ×{count} ({})", capacity.trim())
            });
        }
    }
    if !disks.raid.is_empty() {
        let levels = disks.raid.iter().cloned().collect::<Vec<_>>().join(" / ");
        details.push(format!("{levels}{}", disk_capacity(disks.logical_bytes)));
    }
    details.join(" · ")
}

fn details(device: &HostHardware, available: f32) -> Vec<Detail> {
    let mut parts = vec![];
    if !device.cpu.is_empty() || device.cpu_cores.is_some() {
        let mut cpu = Detail::processor(&device.cpu, false);
        if let Some(cores) = device.cpu_cores.filter(|n| *n > 0) {
            cpu.label = format!("{} {cores}C", cpu.label).trim_start().into();
            cpu.hint = Some(format!("{} · {cores} 核", device.cpu));
        }
        parts.push(cpu);
    }
    if !device.gpu.is_empty() {
        parts.push(Detail::processor(&device.gpu, true));
    }
    if !device.memory.is_empty() {
        parts.push(Detail::new(
            "memory",
            Icon::Memory,
            device.memory.replace(" · ", " "),
        ));
    }
    if !device.drives.is_empty() {
        let drives = &device.drives;
        let full = drive_label(drives);
        let mut disk = Detail::new("disk", Icon::Drive, full.clone());
        if full.chars().count() > 31 && drives.count() > 0 {
            let total = drives
                .ssd_bytes
                .saturating_add(drives.hdd_bytes)
                .saturating_add(drives.unknown_bytes);
            let mut types = vec![];
            if drives.ssd > 0 {
                types.push("SSD");
            }
            if drives.hdd > 0 {
                types.push("HDD");
            }
            if drives.unknown > 0 {
                types.push("未知");
            }
            disk.label = format!(
                "{} ×{}{}",
                types.join("/"),
                drives.count(),
                disk_capacity(total)
            );
            if let Some(level) = drives.raid.first() {
                disk.label.push_str(" · ");
                disk.label.push_str(level);
                if drives.raid.len() > 1 {
                    disk.label.push('…');
                }
            }
        }
        if drives.count() > 0 {
            disk.hint = Some(format!("{} 块硬盘 · 每类总容量 · {full}", drives.count()));
        }
        parts.push(disk);
    }
    if let Some(ms) = device.last_rtt_ms {
        let mut delay = Detail::new(
            "latency",
            Icon::Latency,
            if ms == 0 {
                "<1 ms".into()
            } else {
                format!("{ms} ms")
            },
        );
        delay.hint = Some("最近一次 SSH 连接延迟".into());
        parts.push(delay);
    }
    // Omit unavailable fields completely. On narrow windows give the connection
    // name and the most recent latency priority, then keep as many whole items as fit.
    let gap = spacing(available);
    for key in ["disk", "gpu", "memory", "cpu", "latency"] {
        let min_width = parts
            .iter()
            .map(|v| {
                let text = match v.key {
                    "cpu" | "gpu" => (v.label.chars().count() as f32 * 7.25).min(88.),
                    _ => v
                        .label
                        .chars()
                        .map(|c| if c.is_ascii() { 6.4 } else { 12. })
                        .sum::<f32>(),
                };
                v.icon_size() + 6. + text
            })
            .sum::<f32>()
            + gap * parts.len().saturating_sub(1) as f32;
        if min_width <= available {
            break;
        }
        parts.retain(|v| v.key != key);
    }
    parts
}

fn spacing(available: f32) -> f32 {
    ((available - 550.) / 8.).clamp(10., 26.)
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
        let device = match profile.kind() {
            ProtocolKind::LocalTerminal => self.ui.local_hardware.as_ref()?,
            ProtocolKind::Ssh => self
                .settings
                .settings()
                .ssh_hardware
                .get(&systems::destination(profile)?)?,
            _ => return None,
        };
        let available = (width - 275.).min(798.);
        let parts = details(device, available);
        if parts.is_empty() {
            return None;
        }
        Some(
            div()
                .flex()
                .items_center()
                .flex_shrink_0()
                .max_w(px(available))
                .gap(px(spacing(available)))
                .children(parts.into_iter().map(|part| part.draw(&profile.id, p))),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monochrome_vendor_marks_keep_the_family_model_and_reported_cores() {
        for (name, gpu, label) in [
            (
                "Intel(R) Xeon(R) Gold 6338 CPU @ 2.00GHz",
                false,
                "Xeon Gold 6338",
            ),
            (
                "Intel(R) Xeon(R) CPU E5-2670 v3 @ 2.30GHz",
                false,
                "Xeon E5-2670 v3",
            ),
            (
                "13th Gen Intel(R) Core(TM) i9-13900H",
                false,
                "Core i9-13900H",
            ),
            ("Intel® Core™ Ultra 7 155H", false, "Core Ultra 7 155H"),
            (
                "AMD Ryzen 9 9950X 16-Core Processor",
                false,
                "Ryzen 9 9950X",
            ),
            ("AMD EPYC 7763", false, "EPYC 7763"),
            ("Qualcomm Snapdragon X Elite", false, "Snapdragon X Elite"),
            ("NVIDIA GeForce RTX 4090 ×2", true, "GeForce RTX 4090 ×2"),
            ("Intel(R) Arc(TM) A770 Graphics", true, "Arc A770 Graphics"),
            ("Radeon RX 7900 XTX", true, "Radeon RX 7900 XTX"),
            ("Apple M5 Pro", false, "M5 Pro"),
            ("国产芯片", false, "国产芯片"),
        ] {
            let detail = Detail::processor(name, gpu);
            assert_eq!(detail.label, label);
            assert_eq!(detail.hint.as_deref(), Some(name));
        }
        let host = HostHardware {
            cpu: "AMD Ryzen 9 9950X 16-Core Processor".into(),
            cpu_cores: Some(4),
            ..Default::default()
        };
        assert_eq!(details(&host, 550.)[0].label, "Ryzen 9 9950X 4C");
        assert!(matches!(details(&host, 550.)[0].icon, Icon::Amd));
        assert!(matches!(
            Detail::processor("NVIDIA A100-SXM4-80GB", true).icon,
            Icon::Nvidia
        ));
        assert_eq!(disk_capacity(1_000_555_581_440), " 1 TB");
        assert_eq!(disk_capacity(512_110_190_592), " 512 GB");
        assert_eq!(
            drive_label(&rift_core::HostDrives {
                ssd: 2,
                ssd_bytes: 2_000_000_000_000,
                hdd: 1,
                hdd_bytes: 4_000_000_000_000,
                raid: ["RAID 1".to_owned()].into(),
                ..Default::default()
            }),
            "SSD ×2 (2 TB) · HDD ×1 (4 TB) · RAID 1"
        );
    }

    #[test]
    fn no_missing_columns_and_older_latency_survives_narrow_layouts() {
        let host = HostHardware {
            cpu: "AMD Ryzen 9 9950X".into(),
            memory: "16 GB · DDR5".into(),
            drives: rift_core::HostDrives {
                unknown: 1,
                ..Default::default()
            },
            last_rtt_ms: Some(285),
            ..Default::default()
        };
        assert_eq!(
            details(&host, 700.)
                .into_iter()
                .map(|v| v.label)
                .collect::<Vec<_>>(),
            ["Ryzen 9 9950X", "16 GB DDR5", "1 块", "285 ms"]
        );
        assert!(details(&host, 186.).iter().any(|a| a.key == "latency"));
        assert!(details(&host, 20.).is_empty());
        assert!(details(&HostHardware::default(), 800.).is_empty());
    }
}
