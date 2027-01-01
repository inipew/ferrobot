//! What the machine is and how busy it is. Reads /proc and /sys itself and leaves out whatever
//! the system does not have or does not let us see (Android hides a lot without root).
//!
//! Neither the hostname nor any IP address is shown: the result often ends up in a group.

use std::collections::HashMap;
use std::fs::read_to_string;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use tokio::process::Command as Process;

use super::status::disk;
use crate::app::App;
use crate::ctx::Ctx;
use crate::plugin::{ActionFn, Answer, Command, Plugin, Press};
use crate::ui::{Button, Keyboard, Text, View};
use crate::util::{fmt_bytes, fmt_duration};
use crate::{action, cmd, process};

/// How long CPU and network are watched.
const SAMPLE: Duration = Duration::from_millis(300);
const GETPROP: &str = "/system/bin/getprop";
const TOP: usize = 8;

pub struct SysInfo;

impl Plugin for SysInfo {
    fn name(&self) -> &'static str {
        "sysinfo"
    }
    fn commands(&self) -> Vec<Command> {
        vec![cmd!(
            Owner,
            ["sysinfo", "sys"],
            "[proses]",
            "Tampilkan info mesin: perangkat, CPU, suhu, RAM, disk, baterai, dan jaringan. Tambahkan kata proses untuk melihat proses terberat",
            sysinfo
        )]
    }
    fn actions(&self) -> Vec<(&'static str, ActionFn)> {
        vec![action!("sysinfo", press)]
    }
}

async fn sysinfo(c: &Ctx) -> Result<()> {
    let processes = match c.args.as_str() {
        "" => false,
        "proses" => true,
        _ => bail!("pilihannya `.sysinfo`, atau `.sysinfo proses`"),
    };
    c.show(view(&c.app, processes).await?).await
}

async fn press(p: &Press) -> Result<Answer> {
    Ok(Answer::View(view(&p.app, p.arg == "proses").await?))
}

async fn view(app: &App, processes: bool) -> Result<View> {
    let root = Path::new("/");
    let hint = |t: Text, other| t.hint(format!("Lihat juga: {}{other}", app.config.prefix));
    if processes {
        let text =
            tokio::task::spawn_blocking(move || top(Text::new().title("📊 Proses terberat"), root))
                .await?;
        let typed = hint(text.clone(), "sysinfo");
        let keys = [
            Button::call("🔄 Segarkan", "sysinfo", "proses"),
            Button::call("🖥 Mesin", "sysinfo", ""),
        ];
        let keys = Keyboard::new().row(keys).close();
        return Ok(View::both(text).keys(keys).without_buttons(typed));
    }
    let phone = Phone::ask().await;
    let data = app.config.data_dir.clone();
    let machine = tokio::task::spawn_blocking(move || machine(root, &data, &phone));
    // Where sections fold, the processes do not get in the way.
    let (text, processes) = match app.assistant.get() {
        None => (machine.await?, None),
        Some(_) => {
            let section = Text::new().folded("📊 Proses terberat");
            let processes = tokio::task::spawn_blocking(move || top(section, root));
            (machine.await?, Some(processes.await?))
        }
    };
    let typed = hint(text.clone(), "sysinfo proses");
    let again = Button::call("🔄 Segarkan", "sysinfo", "");
    Ok(match processes {
        // Everything in one place, so there is no other page to go to.
        Some(p) => View::both(text.join(p))
            .keys(Keyboard::new().row([again]).close())
            .without_buttons(typed),
        None => View::new(typed),
    })
}

/// What only Android's own properties tell.
#[derive(Default)]
struct Phone {
    model: Option<String>,
    version: Option<String>,
    soc: Option<String>,
}

impl Phone {
    async fn ask() -> Self {
        if !Path::new(GETPROP).exists() {
            return Self::default();
        }
        let get = async |key: &str| {
            let out = process::output(Process::new(GETPROP).arg(key), Duration::from_secs(3)).await;
            filled(&String::from_utf8_lossy(&out.ok()?.stdout))
        };
        let (brand, model, version, soc) = tokio::join!(
            get("ro.product.manufacturer"),
            get("ro.product.model"),
            get("ro.build.version.release"),
            get("ro.soc.model"),
        );
        let model = model.map(|m| match brand {
            Some(b) if !m.to_lowercase().starts_with(&b.to_lowercase()) => format!("{b} {m}"),
            _ => m,
        });
        Self { model, version: version.map(|v| format!("Android {v}")), soc }
    }
}

/// The text without surrounding space (and the zero byte of device trees), if any is left.
fn filled(s: &str) -> Option<String> {
    let s = s.trim_matches(|c: char| c.is_whitespace() || c == '\0');
    (!s.is_empty()).then(|| s.to_string())
}

fn read(path: impl AsRef<Path>) -> Option<String> {
    filled(&read_to_string(path).ok()?)
}

fn number(path: impl AsRef<Path>) -> Option<i64> {
    read(path)?.parse().ok()
}

/// Entries of a folder, in a stable order.
fn entries(dir: impl AsRef<Path>) -> Vec<std::path::PathBuf> {
    let mut all: Vec<_> =
        std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect();
    all.sort();
    all
}

fn machine(root: &Path, data: &Path, phone: &Phone) -> Text {
    let at = |p: &str| root.join(p);
    let cpu_before = read(at("proc/stat")).and_then(|s| cpu_times(&s));
    let net_before = read(at("proc/net/dev")).map(|s| traffic(&s)).unwrap_or_default();
    let start = Instant::now();
    std::thread::sleep(SAMPLE);
    let took = start.elapsed().as_secs_f64();

    let model = phone.model.clone().or_else(|| {
        read(at("proc/device-tree/model")).or_else(|| {
            // Boards without a name come with a placeholder.
            read(at("sys/class/dmi/id/product_name")).filter(|n| !n.contains("O.E.M."))
        })
    });
    let os = phone.version.clone().or_else(|| {
        let text = read(at("etc/os-release"))?;
        let name = text.lines().find_map(|l| l.strip_prefix("PRETTY_NAME="))?;
        filled(name.trim_matches('"'))
    });
    let uptime = read(at("proc/uptime"))
        .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
        .map(|s| fmt_duration(Duration::from_secs(s as u64)));
    let mut t = Text::new()
        .title("🖥 Info mesin")
        .field_opt("Perangkat", model)
        .field("OS", os.unwrap_or_else(|| std::env::consts::OS.into()))
        .field_opt("Kernel", read(at("proc/sys/kernel/osrelease")))
        .field("Arsitektur", std::env::consts::ARCH)
        .field_opt("Uptime", uptime);

    let info = read(at("proc/cpuinfo")).unwrap_or_default();
    let count = std::thread::available_parallelism().map_or(1, |n| n.get());
    t = t
        .section("CPU")
        .field_opt("Chip", phone.soc.clone().or_else(|| cpu_value(&info, "Hardware")))
        .field("Core", cores(&info).unwrap_or_else(|| count.to_string()))
        .field_opt("Frekuensi", frequency(root))
        .field_opt("Suhu", temperature(root).map(degrees))
        .field_opt("Load", read(at("proc/loadavg")).map(|l| first_words(&l, 3)));
    let cpu_after = read(at("proc/stat")).and_then(|s| cpu_times(&s));
    if let Some((busy, total)) = cpu_before.zip(cpu_after).and_then(|(a, b)| used(a, b)) {
        t = t.meter("Pemakaian", "", busy, total);
    }

    let mem = read(at("proc/meminfo")).unwrap_or_default();
    let mem = |key: &str| {
        let line = mem.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(':'))?;
        line.split_whitespace().next()?.parse::<u64>().ok().map(|kib| kib * 1024)
    };
    let share = |t: Text, label: &str, free: u64, total: u64| {
        let used = total.saturating_sub(free);
        let value = format!("{} / {}", fmt_bytes(used), fmt_bytes(total));
        t.meter(label, &value, used, total)
    };
    // Part of a disk is often reserved for the system, so "used" would be too much.
    let space = |t: Text, label: &str, free: u64, total: u64| {
        let value = format!("{} bebas dari {}", fmt_bytes(free), fmt_bytes(total));
        t.meter(label, &value, total.saturating_sub(free), total)
    };
    t = t.section("Memori dan disk");
    if let Some((total, free)) = mem("MemTotal").zip(mem("MemAvailable")) {
        t = share(t, "RAM", free, total);
    }
    if let Some((total, free)) = mem("SwapTotal").zip(mem("SwapFree")).filter(|(n, _)| *n > 0) {
        t = share(t, "Swap", free, total);
    }
    // On Android the root is a small read-only image that says nothing.
    let system = disk(root).filter(|_| phone.version.is_none());
    let own = disk(data);
    if let Some((free, total)) = system {
        t = space(t, "Disk", free, total);
    }
    if let Some((free, total)) = own.filter(|o| system.is_none_or(|s| s.1 != o.1)) {
        t = space(t, if system.is_some() { "Disk data bot" } else { "Disk" }, free, total);
    }

    if let Some(b) = battery(root) {
        t = t.section("Baterai").line(b);
    }
    let after = read(at("proc/net/dev")).map(|s| traffic(&s)).unwrap_or_default();
    if let Some((name, (down, up))) = after.into_iter().max_by_key(|(_, (d, u))| d + u) {
        let (d0, u0) = net_before.get(&name).copied().unwrap_or((down, up));
        let speed = |now: u64, then: u64| {
            fmt_bytes((now.saturating_sub(then) as f64 / took.max(0.1)) as u64)
        };
        t = t
            .section(format!("Jaringan ({name})"))
            .field("⬇️ Unduh", format!("{}/s, total {}", speed(down, d0), fmt_bytes(down)))
            .field("⬆️ Unggah", format!("{}/s, total {}", speed(up, u0), fmt_bytes(up)));
    }
    t
}

fn first_words(s: &str, n: usize) -> String {
    s.split_whitespace().take(n).collect::<Vec<_>>().join(" ")
}

fn degrees(t: f64) -> String {
    format!("{t:.1} °C")
}

/// `(busy, total)` of all cores since the start, from /proc/stat.
fn cpu_times(stat: &str) -> Option<(u64, u64)> {
    let line = stat.lines().next()?.strip_prefix("cpu ")?;
    // user nice system idle iowait irq softirq steal. The guest times after these are already
    // part of the first two.
    let n: Vec<u64> = line.split_whitespace().take(8).map_while(|x| x.parse().ok()).collect();
    let total: u64 = n.iter().sum();
    let idle = n.get(3)? + n.get(4).unwrap_or(&0);
    Some((total - idle, total))
}

/// The same between two moments. The time spent waiting may run backwards a little.
fn used(a: (u64, u64), b: (u64, u64)) -> Option<(u64, u64)> {
    let total = b.1.checked_sub(a.1).filter(|t| *t > 0)?;
    Some((b.0.saturating_sub(a.0).min(total), total))
}

fn cpu_value(info: &str, key: &str) -> Option<String> {
    info.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        (k.trim() == key).then(|| filled(v))?
    })
}

/// `2× Cortex-A76 + 6× Cortex-A55`, or the model that the processor gives itself.
fn cores(info: &str) -> Option<String> {
    let mut kinds: Vec<(String, usize)> = vec![];
    let mut add = |name: String| match kinds.iter_mut().find(|(k, _)| *k == name) {
        Some((_, n)) => *n += 1,
        None => kinds.push((name, 1)),
    };
    for one in info.split("\n\n").filter(|b| cpu_value(b, "processor").is_some()) {
        let name = cpu_value(one, "model name").or_else(|| {
            let arm = cpu_value(one, "CPU implementer")? == "0x41";
            arm.then(|| arm_core(&cpu_value(one, "CPU part")?).map(str::to_string))?
        });
        add(name.unwrap_or_else(|| "core".into()));
    }
    let all: Vec<_> = kinds.iter().rev().map(|(k, n)| format!("{n}× {k}")).collect();
    (!all.is_empty()).then(|| all.join(" + "))
}

fn arm_core(part: &str) -> Option<&'static str> {
    Some(match part {
        "0xd03" => "Cortex-A53",
        "0xd04" => "Cortex-A35",
        "0xd05" => "Cortex-A55",
        "0xd07" => "Cortex-A57",
        "0xd08" => "Cortex-A72",
        "0xd09" => "Cortex-A73",
        "0xd0a" => "Cortex-A75",
        "0xd0b" => "Cortex-A76",
        "0xd0c" => "Neoverse-N1",
        "0xd0d" => "Cortex-A77",
        "0xd40" => "Neoverse-V1",
        "0xd41" => "Cortex-A78",
        "0xd44" => "Cortex-X1",
        "0xd46" => "Cortex-A510",
        "0xd47" => "Cortex-A710",
        "0xd48" => "Cortex-X2",
        "0xd49" => "Neoverse-N2",
        "0xd4d" => "Cortex-A715",
        "0xd4e" => "Cortex-X3",
        "0xd4f" => "Neoverse-V2",
        "0xd80" => "Cortex-A520",
        "0xd81" => "Cortex-A720",
        "0xd82" => "Cortex-X4",
        _ => return None,
    })
}

/// The fastest core now, and the most that any can do.
fn frequency(root: &Path) -> Option<String> {
    let best = |file: &str| {
        let dirs = entries(root.join("sys/devices/system/cpu"));
        dirs.iter().filter_map(|d| number(d.join("cpufreq").join(file))).max()
    };
    let ghz = |khz: i64| format!("{:.2} GHz", khz as f64 / 1e6);
    let max = best("cpuinfo_max_freq")?;
    Some(match best("scaling_cur_freq") {
        Some(now) => format!("{} dari {}", ghz(now), ghz(max)),
        None => format!("maksimal {}", ghz(max)),
    })
}

/// The hottest sensor of the processor.
fn temperature(root: &Path) -> Option<f64> {
    // Thousandths of a degree by the rules, but some phones give whole degrees.
    let celsius = |n: i64| if n.abs() >= 1000 { n as f64 / 1000.0 } else { n as f64 };
    let sane = |t: &f64| (1.0..130.0).contains(t);
    let zones = entries(root.join("sys/class/thermal")).into_iter().filter_map(|z| {
        let kind = read(z.join("type"))?.to_lowercase();
        let cpu = ["cpu", "x86_pkg", "soc"].iter().any(|k| kind.contains(k));
        cpu.then(|| number(z.join("temp")))?
    });
    let chips = entries(root.join("sys/class/hwmon")).into_iter().filter_map(|h| {
        let name = read(h.join("name"))?;
        let cpu = ["coretemp", "k10temp", "zenpower", "cpu_thermal"].contains(&name.as_str());
        cpu.then(|| number(h.join("temp1_input")))?
    });
    zones.chain(chips).map(celsius).filter(sane).reduce(f64::max)
}

/// `82%, mengisi daya, 31.0 °C`
fn battery(root: &Path) -> Option<String> {
    let dir = entries(root.join("sys/class/power_supply")).into_iter().find(|d| {
        let is = |file, value: &str| read(d.join(file)).is_some_and(|v| v == value);
        // "Device": the battery of a mouse or the like.
        is("type", "Battery") && !is("scope", "Device") && number(d.join("capacity")).is_some()
    })?;
    let mut out = format!("{}%", number(dir.join("capacity"))?);
    let state = match read(dir.join("status")).as_deref() {
        Some("Charging") => "mengisi daya",
        Some("Discharging") => "dipakai",
        Some("Full") => "penuh",
        Some("Not charging") => "tidak mengisi",
        _ => "",
    };
    if !state.is_empty() {
        out = format!("{out}, {state}");
    }
    if let Some(t) = number(dir.join("temp")) {
        out = format!("{out}, {}", degrees(t as f64 / 10.0));
    }
    if let Some(n) = number(dir.join("cycle_count")).filter(|n| *n > 0) {
        out = format!("{out}, {n} siklus");
    }
    Some(out)
}

/// Bytes received and sent per interface, from /proc/net/dev. Without the ones that only carry
/// the traffic of another once more.
fn traffic(dev: &str) -> HashMap<String, (u64, u64)> {
    const VIRTUAL: &[&str] =
        &["lo", "tun", "tap", "wg", "docker", "veth", "br-", "virbr", "dummy", "ifb", "tailscale"];
    let line = |l: &str| {
        let (name, rest) = l.split_once(':')?;
        let name = name.trim();
        let n: Vec<u64> = rest.split_whitespace().map_while(|x| x.parse().ok()).collect();
        let real = !VIRTUAL.iter().any(|v| name.starts_with(v));
        let seen = (*n.first()?, *n.get(8)?);
        (real && seen != (0, 0)).then(|| (name.to_string(), seen))
    };
    dev.lines().filter_map(line).collect()
}

struct Running {
    name: String,
    ticks: u64,
    pages: u64,
}

/// From /proc/<pid>/stat. The name is in parentheses and may itself contain some.
fn running(stat: &str) -> Option<Running> {
    let (start, rest) = stat.rsplit_once(')')?;
    let name = start.split_once('(')?.1.to_string();
    let f: Vec<&str> = rest.split_whitespace().collect();
    let n = |i: usize| f.get(i)?.parse::<u64>().ok();
    Some(Running { name, ticks: n(11)? + n(12)?, pages: n(21)? })
}

fn all_running(root: &Path) -> HashMap<String, Running> {
    let dirs = entries(root.join("proc")).into_iter();
    dirs.filter_map(|d| {
        let pid = d.file_name()?.to_str()?.to_string();
        pid.bytes().all(|b| b.is_ascii_digit()).then_some(())?;
        // It may have ended in the meantime.
        Some((pid, running(&read(d.join("stat"))?)?))
    })
    .collect()
}

/// The full program name: the kernel keeps only 15 characters. Never the arguments, which can
/// hold passwords.
fn full_name(root: &Path, pid: &str, short: &str) -> String {
    let line = read_to_string(root.join("proc").join(pid).join("cmdline")).unwrap_or_default();
    let program = line.split(['\0', ' ']).next().unwrap_or_default();
    let name = program.rsplit('/').next().unwrap_or_default().trim_end_matches(':');
    // An interpreter says less than the name that the program gave itself.
    if name.starts_with(short) && !short.is_empty() { name.into() } else { short.into() }
}

#[cfg(unix)]
fn page_size() -> u64 {
    // SAFETY: only asks for a number.
    u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap_or(4096)
}

#[cfg(not(unix))]
fn page_size() -> u64 {
    4096
}

/// The processes that use the most CPU, then the most RAM.
fn top(start: Text, root: &Path) -> Text {
    let times = || read(root.join("proc/stat")).and_then(|s| cpu_times(&s));
    let (cpu, before) = (times(), all_running(root));
    std::thread::sleep(SAMPLE);
    let (cpu, now) = (cpu.zip(times()).and_then(|(a, b)| used(a, b)), all_running(root));
    let count = now.len();
    let mut all: Vec<_> = now
        .into_iter()
        .map(|(pid, r)| {
            let then = before.get(&pid).map_or(r.ticks, |b| b.ticks);
            (r.ticks.saturating_sub(then), r.pages, pid, r.name)
        })
        .collect();
    all.sort_by_key(|x| std::cmp::Reverse((x.0, x.1)));
    let rows: Vec<_> = all
        .iter()
        .take(TOP)
        .map(|(ticks, pages, pid, name)| {
            let share = match cpu {
                Some((_, total)) => format!("{:.0}%", *ticks as f64 * 100.0 / total as f64),
                None => "?".into(),
            };
            let name = full_name(root, pid, name);
            [share, fmt_bytes(pages * page_size()), crate::ui::truncate(&name, 22)]
        })
        .collect();
    let mut table = vec![["CPU".to_string(), "RAM".into(), "Proses".into()]];
    table.extend(rows);
    start.table(&table).line(format!("{count} proses terlihat. 100% CPU berarti semua core penuh."))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(root: &Path, files: &[(&str, &str)]) {
        for (p, text) in files {
            let p = root.join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
    }

    fn cpu(n: usize, part: &str) -> String {
        format!("processor\t: {n}\nCPU implementer\t: 0x41\nCPU part\t: {part}\n\n")
    }

    #[test]
    fn a_phone() {
        let d = tempfile::tempdir().unwrap();
        let mut info: String = (0..6).map(|n| cpu(n, "0xd05")).collect();
        info += &(6..8).map(|n| cpu(n, "0xd0b")).collect::<String>();
        put(
            d.path(),
            &[
                ("proc/cpuinfo", &info),
                ("proc/uptime", "93784.12 1.0"),
                ("proc/loadavg", "1.10 2.20 3.30 2/900 1"),
                (
                    "proc/meminfo",
                    "MemTotal: 6000000 kB\nMemAvailable: 1500000 kB\nSwapTotal: 4000000 kB\nSwapFree: 3000000 kB\n",
                ),
                (
                    "proc/net/dev",
                    "h\nh\n lo: 99999999 1 0 0 0 0 0 0 99999999\nwlan0: 2048 1 0 0 0 0 0 0 1024\n tun0:5000 1 0 0 0 0 0 0 5000\n",
                ),
                ("sys/devices/system/cpu/cpu7/cpufreq/cpuinfo_max_freq", "2050000\n"),
                ("sys/devices/system/cpu/cpu7/cpufreq/scaling_cur_freq", "1200000\n"),
                ("sys/class/thermal/thermal_zone0/type", "mtktscpu\n"),
                ("sys/class/thermal/thermal_zone0/temp", "47500\n"),
                ("sys/class/thermal/thermal_zone1/type", "mtktspmic\n"),
                ("sys/class/thermal/thermal_zone1/temp", "90000\n"),
                ("sys/class/thermal/thermal_zone2/type", "cpu-off\n"),
                ("sys/class/thermal/thermal_zone2/temp", "-127000\n"),
                ("sys/class/power_supply/ac/type", "Mains\n"),
                ("sys/class/power_supply/battery/type", "Battery\n"),
                ("sys/class/power_supply/battery/capacity", "82\n"),
                ("sys/class/power_supply/battery/status", "Charging\n"),
                ("sys/class/power_supply/battery/temp", "310\n"),
            ],
        );
        let phone = Phone {
            model: Some("Redmi Note 10S".into()),
            version: Some("Android 17".into()),
            soc: Some("MT6785V/CC".into()),
        };
        // No /proc/stat, as on Android without root.
        let t = machine(d.path(), d.path(), &phone).html();
        for want in [
            "Perangkat: Redmi Note 10S",
            "OS: Android 17",
            "Uptime: 1d 2h 3m 4s",
            "Core: 2× Cortex-A76 + 6× Cortex-A55",
            "Frekuensi: 1.20 GHz dari 2.05 GHz",
            "Suhu: 47.5 °C",
            "75%",
            "Swap:",
            "82%, mengisi daya, 31.0 °C",
            "Jaringan (wlan0)",
            "⬇️ Unduh: 0 B/s, total 2.0 KiB",
        ] {
            assert!(t.contains(want), "{want}\n{t}");
        }
    }

    #[test]
    fn nothing_readable() {
        let d = tempfile::tempdir().unwrap();
        let t = machine(d.path(), d.path(), &Phone::default()).html();
        assert!(t.contains("Core:") && !t.contains("Baterai") && !t.contains("Jaringan"), "{t}");
        assert!(top(Text::new(), d.path()).html().contains("0 proses"));
    }

    #[test]
    fn cpu_time() {
        let a = cpu_times("cpu  100 0 100 700 100 0 0 0 50 0\ncpu0 1").unwrap();
        assert_eq!(a, (200, 1000));
        assert_eq!(used(a, (250, 1100)), Some((50, 100)));
        assert_eq!(used(a, a), None);
        assert_eq!(
            cores("processor: 0\nmodel name: EPYC\n\nprocessor: 1\nmodel name: EPYC"),
            Some("2× EPYC".into())
        );
    }

    #[test]
    fn process_names() {
        let fields = "S 1 1 1 0 -1 0 0 0 0 0 30 12 0 0 20 0 1 0 5 9999 77 0";
        let r = running(&format!("42 (a) b (c)) {fields}")).unwrap();
        assert_eq!((r.name.as_str(), r.ticks, r.pages), ("a) b (c)", 42, 77));
        let d = tempfile::tempdir().unwrap();
        put(
            d.path(),
            &[
                ("proc/1/cmdline", "/usr/bin/a-very-long-program\0--password=rahasia"),
                ("proc/2/cmdline", "python3\0bot.py"),
            ],
        );
        assert_eq!(full_name(d.path(), "1", "a-very-long-pro"), "a-very-long-program");
        assert_eq!(full_name(d.path(), "2", "mybot"), "mybot");
        assert_eq!(full_name(d.path(), "3", "kworker/0:1"), "kworker/0:1");
    }
}
