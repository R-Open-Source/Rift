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
            // Only the middle 5.7 units of AMD's square 24-unit viewBox
            // contain ink. Match the optical height of the Intel wordmark.
            Icon::Amd => 36.,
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
            .when(elastic, |e| {
                e.max_w(px(if self.key == "cpu" { 266. } else { 202. }))
            })
            .child(icon)
            .child(
                div()
                    .debug_selector(move || selector.clone())
                    .min_w(px(0.))
                    .truncate()
                    .when(elastic, |s| s.text_ellipsis_middle())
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

use rift_core::{DriveKind, HostDrives, RaidQuery};

fn cpu_specs(device: &HostHardware) -> String {
    let mut specs = Vec::new();
    if let Some(c) = device.cpu_cores.filter(|c| *c > 0) {
        specs.push(format!("{c}C"));
    }
    if let Some(t) = device.cpu_threads.filter(|t| *t > 0) {
        specs.push(format!("{t}T"));
    }
    specs.join(" ")
}

fn array_label(array: &rift_core::HostArray) -> String {
    if array.members == 0 {
        array.level.clone()
    } else {
        format!("{}  ·  {} 块成员盘", array.level, array.members)
    }
}

fn array_text(disks: &HostDrives) -> Vec<String> {
    // A global result (e.g. Linux md or a CLI drive group) does not name
    // a volume. Never assign it by position, size or an identical model.
    let mut values = disks.arrays.iter().map(array_label).collect::<Vec<_>>();
    for level in &disks.raid {
        if level != "RAID"
            && !disks.arrays.iter().any(|a| &a.level == level)
            && !disks
                .devices
                .iter()
                .any(|d| d.array.as_ref().is_some_and(|a| &a.level == level))
        {
            values.push(level.clone());
        }
    }
    let per_volume = disks.devices.iter().any(|d| d.array.is_some());
    if values.is_empty() && !per_volume {
        let hint = match disks.raid_query {
            Some(RaidQuery::Denied) => "当前账号无权读取阵列配置",
            _ if disks.raid_controller || disks.raid.contains("RAID") => "级别未知",
            _ => return values,
        };
        values.push(hint.to_owned());
    }
    values
}

fn drive_rows(disks: &HostDrives) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    if disks.total_bytes() > 0 {
        rows.push((
            "磁盘总容量".into(),
            disk_capacity(disks.total_bytes()).trim().to_owned(),
        ));
    }
    if disks.devices.is_empty() {
        // Old caches only have totals by medium. Never divide an aggregate
        // by its count to guess the size of a system disk.
        for (kind, count, bytes) in [
            ("SSD", disks.ssd, disks.ssd_bytes),
            ("HDD", disks.hdd, disks.hdd_bytes),
            ("磁盘", disks.unknown, disks.unknown_bytes),
        ] {
            if count == 0 {
                continue;
            }
            let value = if bytes > 0 {
                format!("×{count}  ·  合计{}", disk_capacity(bytes))
            } else {
                format!("×{count}")
            };
            rows.push((kind.into(), value));
        }
        if disks.logical_bytes > 0 {
            rows.push((
                "阵列卷".into(),
                disk_capacity(disks.logical_bytes).trim().into(),
            ));
        }
    } else {
        let mut controllers = disks
            .devices
            .iter()
            .filter(|d| d.kind == DriveKind::Logical)
            .filter_map(|d| rift_desktop::host_hardware::megaraid_model(&d.model));
        // Several volumes can report the same controller name. Group its
        // model once but do not infer the number of controller cards.
        let shared = controllers
            .next()
            .filter(|sku| controllers.all(|other| other == *sku));
        if let Some(model) = shared {
            rows.push(("阵列控制器".into(), format!("MegaRAID {model}")));
        }
        let systems = disks.devices.iter().filter(|d| d.system).count();
        let mut ordinal = 0;
        for disk in &disks.devices {
            let role = if disk.system {
                if systems == 1 {
                    "系统盘".into()
                } else {
                    "系统盘成员".into()
                }
            } else {
                ordinal += 1;
                format!("磁盘 {ordinal}")
            };
            let medium = match disk.kind {
                DriveKind::Ssd => "SSD",
                DriveKind::Hdd => "HDD",
                DriveKind::Virtual => "虚拟盘",
                DriveKind::Logical => "逻辑卷",
                DriveKind::Unknown => "类型未知",
            };
            // Keep common enterprise capacities such as 7.68 TB distinct
            // from a rounded total in the table.
            let capacity = if (1_000_000_000_000..100_000_000_000_000).contains(&disk.bytes) {
                let tb = format!("{:.2}", disk.bytes as f64 / 1_000_000_000_000.);
                format!("{} TB", tb.trim_end_matches('0').trim_end_matches('.'))
            } else {
                disk_capacity(disk.bytes).trim().to_owned()
            };
            let mut value = if let Some(array) = &disk.array {
                format!("{capacity}  ·  {}", array_label(array))
            } else if disk.kind == DriveKind::Logical {
                format!("{capacity}  ·  {medium}")
            } else {
                format!("{medium}  ·  {capacity}")
            };
            let controller_name = shared.is_some()
                && disk.kind == DriveKind::Logical
                && rift_desktop::host_hardware::megaraid_model(&disk.model) == shared;
            if !disk.model.is_empty() && !controller_name {
                value.push_str("  ·  ");
                value.push_str(&disk.model)
            }
            rows.push((role, value));
        }
    }
    rows.extend(
        array_text(disks)
            .into_iter()
            .map(|value| ("阵列".into(), value)),
    );
    rows
}

fn details(device: &HostHardware, available: f32) -> Vec<Detail> {
    let mut parts = vec![];
    if !device.cpu.is_empty() || device.cpu_cores.is_some() || device.cpu_threads.is_some() {
        let mut cpu = Detail::processor(&device.cpu, false);
        let topology = cpu_specs(device);
        if let Some(n) = device.cpu_sockets.filter(|n| *n > 1) {
            cpu.label = format!("{} ×{n}", cpu.label);
        }
        if !topology.is_empty() {
            cpu.label = format!("{} {topology}", cpu.label).trim_start().into();
        }
        cpu.hint = Some(format!("{}  {}", device.cpu, topology).trim().to_owned());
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
    let bytes = device.drives.total_bytes();
    if bytes > 0 {
        parts.push(Detail::new(
            "disk",
            Icon::Drive,
            disk_capacity(bytes).trim().to_owned(),
        ));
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
        let details = matches!(&self.ui.menu,Some((Menu::Details(id),_)) if self.store.get(id).is_some_and(|p|p.kind()==ProtocolKind::LocalTerminal));
        let listing = self.active_tab().is_none()
            && !self.showing_credentials()
            && !self.showing_devices()
            && !self.showing_reign()
            && self.settings.settings().connection_list_view
            && self
                .store
                .profiles()
                .iter()
                .any(|p| p.kind() == ProtocolKind::LocalTerminal);
        if self.ui.local_hardware.is_some() || !(details || listing) {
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

    fn hardware_for(&self, profile: &ConnectionProfile) -> Option<&HostHardware> {
        match profile.kind() {
            ProtocolKind::LocalTerminal => self.ui.local_hardware.as_ref(),
            ProtocolKind::Ssh => self
                .settings
                .settings()
                .ssh_hardware
                .get(&systems::destination(profile)?),
            _ => None,
        }
    }

    pub(super) fn profile_details(
        &self,
        profile: &ConnectionProfile,
        height: Pixels,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let header = div()
            .flex()
            .items_center()
            .gap(px(12.))
            .flex_shrink_0()
            .child(
                div()
                    .size(px(36.))
                    .rounded(px(10.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(p.accent_soft)
                    .child(self.profile_glyph(profile).draw(19., p.accent)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(profile.display_name().to_owned()),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(p.text_muted)
                            .child(format!("{}  ·  详细信息", profile.kind().short_label())),
                    ),
            )
            .when_some(self.hardware_source(profile), |header, (id, obs)| {
                if obs.pending {
                    return header.child(
                        div()
                            .debug_selector(|| "details-refreshing".into())
                            .text_size(px(11.))
                            .text_color(p.text_muted)
                            .child("读取中…"),
                    );
                }
                header
                    .when(obs.refresh_failed, |header| {
                        header.child(
                            div()
                                .text_size(px(11.))
                                .text_color(p.text_muted)
                                .child("刷新失败"),
                        )
                    })
                    .child(icon_button(
                        "details-refresh",
                        Icon::Restart,
                        "通过当前 SSH 会话刷新硬件信息",
                        p,
                        cx.listener(move |app, _, _, cx| app.refresh_hardware(id, cx)),
                    ))
            })
            .child(icon_button(
                "details-close",
                Icon::Close,
                "关闭",
                p,
                cx.listener(|app, _, _, cx| {
                    app.restore_workspace_focus();
                    cx.notify();
                }),
            ));
        let mut blocks = Vec::new();
        let mut info = Vec::<(String, String)>::new();
        match &profile.config {
            ConnectionConfig::Ssh(s) => {
                info.push(("主机".into(), s.host.clone()));
                info.push(("端口".into(), s.port.to_string()));
                info.push(("用户名".into(), s.username.clone()));
                if let Some(gateway) = s
                    .jump_profile_id
                    .as_deref()
                    .and_then(|id| self.store.get(id))
                {
                    info.push(("跳板机".into(), gateway.display_name().to_owned()));
                } else if let Some(via) = &s.jump_host {
                    info.push(("跳板机".into(), via.clone()));
                }
            }
            ConnectionConfig::S3(s) => {
                info.push(("存储桶".into(), s.bucket.clone()));
                if s.endpoint.is_some()
                    && let Some((host, port)) = profile.config.tcp_target()
                {
                    info.push(("服务主机".into(), host));
                    info.push(("端口".into(), port.to_string()));
                }
                info.push(("区域".into(), s.region.clone()));
                if !s.prefix.is_empty() {
                    info.push(("前缀".into(), s.prefix.clone()));
                }
            }
            ConnectionConfig::LocalTerminal(s) => {
                info.push(("Shell".into(), rift_core::resolve_default_shell(s)));
                if let Some(path) = &s.working_dir {
                    info.push(("工作目录".into(), path.to_string_lossy().into_owned()));
                }
            }
            _ => info.push(("地址".into(), profile.endpoint_summary())),
        }
        if let Some(group) = &profile.group {
            info.push(("分组".into(), group.clone()));
        }
        if !profile.tags.is_empty() {
            info.push(("标签".into(), profile.tags.join("、")));
        }
        if let Icon::System(system) = self.profile_glyph(profile) {
            info.push(("操作系统".into(), system.display_name().into()));
        }
        let hardware = self.hardware_for(profile);
        if let Some(ms) = hardware.and_then(|h| h.last_rtt_ms) {
            info.push((
                "上次延迟".into(),
                if ms == 0 {
                    "<1 ms".into()
                } else {
                    format!("{ms} ms")
                },
            ));
        }
        blocks.push(info);
        if let Some(h) = hardware {
            let mut chips = Vec::new();
            if !h.cpu.is_empty() {
                chips.push(("处理器".into(), h.cpu.clone()));
            }
            let topology = cpu_specs(h);
            let sockets = h
                .cpu_sockets
                .filter(|n| *n > 0)
                .map(|n| format!("{n} 路"))
                .unwrap_or_default();
            let combined = [sockets, topology]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("  ·  ");
            if !combined.is_empty() {
                chips.push(("处理器规格".into(), combined));
            }
            if !h.gpu.is_empty() {
                chips.push(("图形处理器".into(), h.gpu.clone()));
            }
            if !h.memory.is_empty() {
                chips.push(("内存".into(), h.memory.clone()));
            }
            if !chips.is_empty() {
                blocks.push(chips);
            }
            if !h.drives.is_empty() {
                blocks.push(drive_rows(&h.drives));
            }
        }
        let mut body = div()
            .id("details-body")
            .flex()
            .flex_col()
            .gap(px(12.))
            .min_h(px(0.))
            .overflow_y_scroll();
        for (section, rows) in blocks.into_iter().enumerate() {
            if section > 0 {
                body = body.child(div().h(px(1.)).flex_shrink_0().bg(p.border));
            }
            for (i, (label, value)) in rows.into_iter().enumerate() {
                body = body.child(
                    div()
                        .flex()
                        .flex_shrink_0()
                        .items_start()
                        .gap(px(12.))
                        .child(
                            div()
                                .w(px(85.))
                                .flex_shrink_0()
                                .text_color(p.text_muted)
                                .child(label),
                        )
                        .child(
                            div()
                                .min_w(px(0.))
                                .flex_1()
                                .debug_selector(move || format!("details-value-{section}-{i}"))
                                .child(value),
                        ),
                );
            }
        }
        if profile.kind() == ProtocolKind::Ssh
            && self.hardware_source(profile).is_none()
            && hardware.is_none_or(|h| h.drives.devices.is_empty())
        {
            body = body.child(
                div()
                    .text_size(px(11.))
                    .text_color(p.text_muted)
                    .child("下次登录 SSH 时读取可用的硬件信息"),
            );
        }
        self.present(
            div()
                .id("profile-details")
                .debug_selector(|| "profile-details".into())
                .w_full()
                .max_w(px(472.))
                .max_h((height - px(48.)).max(px(160.)))
                .flex()
                .flex_col()
                .gap(px(18.))
                .rounded(px(15.))
                .border_1()
                .border_color(p.border)
                .shadow_lg()
                .p(px(20.))
                .bg(p.bg_surface)
                .text_size(px(13.))
                .text_color(p.text_primary)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .child(header)
                .child(body),
            "profile-details-in",
            6.,
            cx,
        )
    }

    pub(super) fn host_details(
        &self,
        profile: &ConnectionProfile,
        width: f32,
        p: ThemePalette,
    ) -> Option<gpui::Div> {
        let device = self.hardware_for(profile)?;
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
            ("AMD Radeon RX 7900 XTX", true, "Radeon RX 7900 XTX"),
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
        for (model, gpu) in [
            ("Ryzen 9 9950X", false),
            ("AMD EPYC 7763", false),
            ("AMD Radeon RX 7900 XTX", true),
            ("Instinct MI300X", true),
        ] {
            assert!(matches!(Detail::processor(model, gpu).icon, Icon::Amd));
        }
        assert!(matches!(
            Detail::processor("NVIDIA A100-SXM4-80GB", true).icon,
            Icon::Nvidia
        ));
        assert_eq!(disk_capacity(1_000_555_581_440), " 1 TB");
        assert_eq!(disk_capacity(512_110_190_592), " 512 GB");
        let node = HostHardware {
            cpu: "Intel(R) Xeon(R) Platinum 8358P CPU @ 2.60GHz".into(),
            cpu_cores: Some(64),
            cpu_threads: Some(128),
            cpu_sockets: Some(2),
            drives: HostDrives {
                ssd: 2,
                hdd: 1,
                ssd_bytes: 8_158_961_467_392,
                hdd_bytes: 17_999_671_066_624,
                raid: ["RAID 1".into()].into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let parts = details(&node, 700.);
        assert_eq!(parts[0].label, "Xeon Platinum 8358P ×2 64C 128T");
        assert_eq!(parts[1].label, "26.2 TB");
        assert_eq!(drive_rows(&node.drives)[0].1, "26.2 TB");
        assert_eq!(drive_rows(&node.drives)[1].0, "SSD");
        assert_eq!(drive_rows(&node.drives)[2].0, "HDD");
    }

    #[test]
    fn detail_rows_separate_logical_capacity_from_array_members() {
        use rift_core::{HostArray, HostDrive};
        let disk = |system, kind, bytes| HostDrive {
            system,
            kind,
            bytes,
            model: String::new(),
            array: None,
        };
        let mut drives = HostDrives {
            ssd_bytes: 8_160_000_000_000,
            logical_bytes: 18_000_000_000_000,
            devices: vec![
                disk(true, DriveKind::Ssd, 480_000_000_000),
                disk(false, DriveKind::Logical, 18_000_000_000_000),
                disk(false, DriveKind::Ssd, 7_680_000_000_000),
            ],
            arrays: vec![HostArray {
                level: "RAID 5".into(),
                members: 4,
            }],
            ..Default::default()
        };
        let rows = drive_rows(&drives);
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0].1, "26.2 TB");
        assert_eq!(rows[1].0, "系统盘");
        assert!(rows[1].1.contains("480 GB"));
        assert!(rows[2].1.contains("18 TB"));
        assert!(rows[3].1.contains("7.68 TB"));
        assert!(rows[4].1.contains("RAID 5") && rows[4].1.contains("4 块"));
        drives.arrays.clear();
        drives.raid_controller = true;
        drives.raid_query = Some(RaidQuery::Denied);
        assert!(array_text(&drives)[0].contains("无权"));
        drives.raid_query = Some(RaidQuery::Missing);
        assert_eq!(array_text(&drives)[0], "级别未知");
    }

    #[test]
    fn controller_is_shown_once_and_volumes_keep_their_own_geometry() {
        use rift_core::{HostArray, HostDrive};
        let volume = |system, bytes, level: &str, members| HostDrive {
            system,
            bytes,
            kind: DriveKind::Logical,
            model: "MR9560-8i".into(),
            array: Some(HostArray {
                level: level.into(),
                members,
            }),
        };
        let mut drives = HostDrives {
            logical_bytes: 26_158_632_534_016,
            devices: vec![
                volume(true, 479_559_942_144, "RAID 1", 2),
                volume(false, 17_999_671_066_624, "RAID 5", 4),
                volume(false, 7_679_401_525_248, "RAID 10", 0),
            ],
            raid_controller: true,
            raid: ["RAID".into(), "RAID 5".into()].into(),
            ..Default::default()
        };
        let rows = drive_rows(&drives);
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0].1, "26.2 TB");
        assert_eq!(rows[1].1, "MegaRAID MR9560-8i");
        assert_eq!(rows[2].0, "系统盘");
        assert_eq!(rows[2].1, "480 GB  ·  RAID 1  ·  2 块成员盘");
        assert_eq!(rows[3].1, "18 TB  ·  RAID 5  ·  4 块成员盘");
        assert_eq!(rows[4].1, "7.68 TB  ·  RAID 10");
        drives.devices[1].array = None;
        drives.raid.clear();
        let partial = drive_rows(&drives);
        assert_eq!(partial[3].1, "18 TB  ·  逻辑卷");
        assert_eq!(partial.len(), 5);
        drives.devices[0].array = None;
        drives.devices[2].array = None;
        drives.raid_query = Some(RaidQuery::Missing);
        let unavailable = drive_rows(&drives);
        assert_eq!(unavailable[5].1, "级别未知");
        assert!(unavailable.iter().all(|(_, value)| !value.contains("工具")));
        assert!(array_text(&HostDrives::default()).is_empty());
    }

    #[test]
    fn no_missing_columns_and_older_latency_survives_narrow_layouts() {
        let host = HostHardware {
            cpu: "AMD Ryzen 9 9950X".into(),
            memory: "16 GB · DDR5".into(),
            drives: rift_core::HostDrives {
                unknown: 1,
                unknown_bytes: 279_000_000_000,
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
            ["Ryzen 9 9950X", "16 GB DDR5", "279 GB", "285 ms"]
        );
        assert!(details(&host, 186.).iter().any(|a| a.key == "latency"));
        assert!(details(&host, 20.).is_empty());
        assert!(details(&HostHardware::default(), 800.).is_empty());
    }
}
