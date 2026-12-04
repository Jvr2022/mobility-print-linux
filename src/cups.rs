use std::path::Path;
use std::process::{Command, Output};

use anyhow::{Context, Result, bail, ensure};

use mobility_print_linux::printer::{Printer, display_name};

pub fn add(printer: &Printer, queue: &str) -> Result<()> {
    validate_queue(queue)?;
    ensure!(
        !printer.authentication || printer.uri.scheme() == "ipps",
        "this printer requires authentication over IPPS; use a trusted IPPS printer URI"
    );
    ensure!(
        !queue_exists(queue)?,
        "CUPS queue {queue} already exists; choose a different name with --queue"
    );
    install(printer, queue, None)?;
    println!("Added {queue}. Select it in your application's print dialog.");
    Ok(())
}

pub fn validate_queue(queue: &str) -> Result<()> {
    ensure!(
        !queue.is_empty()
            && queue.len() <= 127
            && !queue.starts_with('-')
            && queue
                .bytes()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'_' | b'-')),
        "queue names must contain 1 to 127 ASCII letters, numbers, underscores or hyphens"
    );
    Ok(())
}

pub fn queue_exists(queue: &str) -> Result<bool> {
    let scheduler = output(Command::new("/usr/bin/lpstat").arg("-r"), "lpstat")?;
    ensure!(
        scheduler.status.success() && scheduler.stdout.starts_with(b"scheduler is running"),
        "CUPS is unavailable; start cups.service and try again"
    );

    let queues = output(Command::new("/usr/bin/lpstat").arg("-a"), "lpstat")?;
    let listing = String::from_utf8_lossy(&queues.stdout);
    let error = String::from_utf8_lossy(&queues.stderr);
    if !queues.status.success() && error.trim() != "lpstat: No destinations added." {
        bail!("could not list CUPS queues: {}", error.trim());
    }
    Ok(listing.lines().any(|line| {
        line.split_whitespace()
            .next()
            .is_some_and(|name| name.eq_ignore_ascii_case(queue))
    }))
}

pub fn install(printer: &Printer, queue: &str, owner: Option<&str>) -> Result<()> {
    let mut command = lpadmin();
    command.args([
        "-p",
        queue,
        "-D",
        &display_name(&printer.name),
        "-v",
        printer.uri.as_str(),
        "-m",
        "everywhere",
        "-o",
        "printer-is-shared=false",
    ]);
    if let Some(owner) = owner {
        command.args([
            "-u",
            &format!("allow:{owner}"),
            "-o",
            "auth-info-required=none",
            "-o",
            "printer-op-policy=authenticated",
        ]);
    } else {
        if printer.authentication {
            command.args(["-o", "auth-info-required=username,password"]);
        }
        command.arg("-E");
    }
    admin(command)
}

pub fn set_backend(queue: &str, uri: &str) -> Result<()> {
    let mut command = lpadmin();
    command.args(["-p", queue, "-v", uri, "-E"]);
    admin(command)
}

pub fn remove(queue: &str) -> Result<()> {
    let mut command = lpadmin();
    command.args(["-x", queue]);
    admin(command)
}

fn lpadmin() -> Command {
    // Debian installs lpadmin in sbin. Arch puts it in bin.
    let path = "/usr/sbin/lpadmin";
    Command::new(if Path::new(path).is_file() {
        path
    } else {
        "/usr/bin/lpadmin"
    })
}

fn admin(mut command: Command) -> Result<()> {
    let status = command
        .env("LC_ALL", "C")
        .status()
        .context("could not run lpadmin; install CUPS")?;
    ensure!(status.success(), "CUPS could not update the printer queue");
    Ok(())
}

fn output(command: &mut Command, name: &str) -> Result<Output> {
    command
        .env("LC_ALL", "C")
        .output()
        .with_context(|| format!("could not run {name}; install CUPS"))
}

pub fn install_cloud(
    printer_name: &str,
    queue: &str,
    owner: &str,
    cloud: &mobility_print_linux::cloud_queue::CloudQueue,
) -> Result<()> {
    use std::io::Write;

    let mut ppd = tempfile::Builder::new().suffix(".ppd").tempfile()?;
    ppd.write_all(cloud_ppd(&cloud.capabilities).as_bytes())?;
    ppd.flush()?;
    let mut command = lpadmin();
    command
        .args([
            "-p",
            queue,
            "-D",
            printer_name,
            "-v",
            &format!("mobility://localhost/{queue}"),
            "-P",
        ])
        .arg(ppd.path())
        .args([
            "-u",
            &format!("allow:{owner}"),
            "-o",
            "printer-op-policy=authenticated",
            "-o",
            "printer-is-shared=false",
            "-o",
            if cloud.auth_mode.requires_account() {
                "auth-info-required=username,password"
            } else {
                "auth-info-required=none"
            },
            "-E",
        ]);
    admin(command)
}

struct PaperSize {
    key: String,
    title: String,
    width: u32,
    height: u32,
    default: bool,
}

fn papers(capabilities: &mobility_print_linux::cloud_queue::Capabilities) -> Vec<PaperSize> {
    let mut paper = Vec::new();
    for (index, media) in capabilities.media_sizes.iter().take(128).enumerate() {
        let (width, height) = (media.width_microns, media.height_microns);
        if !(10_000..=5_000_000).contains(&width) || !(10_000..=5_000_000).contains(&height) {
            continue;
        }
        if paper
            .iter()
            .any(|entry: &PaperSize| entry.width == width && entry.height == height)
        {
            continue;
        }
        let key = match (width, height) {
            (209_500..=210_500, 296_500..=297_500) => "A4".into(),
            (215_400..=216_400, 278_900..=279_900) => "Letter".into(),
            (296_500..=297_500, 419_500..=420_500) => "A3".into(),
            _ => format!("Media{index}"),
        };
        if paper.iter().any(|entry| entry.key == key) {
            continue;
        }
        let title: String = media
            .name
            .chars()
            .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, ' ' | '-' | '_' | '(' | ')'))
            .take(44)
            .collect();
        paper.push(PaperSize {
            title: if title.trim().is_empty() {
                key.clone()
            } else {
                title
            },
            key,
            width,
            height,
            default: media.is_default,
        });
    }
    if paper.is_empty() {
        paper.push(PaperSize {
            key: "A4".into(),
            title: "A4".into(),
            width: 210_000,
            height: 297_000,
            default: true,
        });
        paper.push(PaperSize {
            key: "Letter".into(),
            title: "Letter".into(),
            width: 215_900,
            height: 279_400,
            default: false,
        });
    }
    paper
}

pub fn cloud_media(
    capabilities: &mobility_print_linux::cloud_queue::Capabilities,
    key: Option<&str>,
) -> (u32, u32) {
    let paper = papers(capabilities);
    let key = key.and_then(|key| key.split(',').next());
    let selected = match key {
        Some("iso_a4_210x297mm") => Some("A4"),
        Some("na_letter_8.5x11in") => Some("Letter"),
        Some("iso_a3_297x420mm") => Some("A3"),
        other => other,
    };
    let media = selected
        .and_then(|key| {
            paper
                .iter()
                .find(|media| media.key.eq_ignore_ascii_case(key))
        })
        .or_else(|| paper.iter().find(|media| media.default))
        .unwrap_or(&paper[0]);
    (media.width, media.height)
}

fn cloud_ppd(capabilities: &mobility_print_linux::cloud_queue::Capabilities) -> String {
    use std::fmt::Write;

    let paper = papers(capabilities);
    let default = paper
        .iter()
        .find(|media| media.default)
        .unwrap_or(&paper[0]);
    let can_color = capabilities
        .color
        .iter()
        .any(|value| value == "STANDARD_COLOR");
    let long_edge = capabilities.duplex.iter().any(|value| value == "LONG_EDGE");
    let short_edge = capabilities
        .duplex
        .iter()
        .any(|value| value == "SHORT_EDGE");

    let mut ppd = String::from(
        r#"*PPD-Adobe: "4.3"
*FormatVersion: "4.3"
*FileVersion: "1.0"
*LanguageVersion: English
*LanguageEncoding: ISOLatin1
*PCFileName: "MOBILITY.PPD"
*Manufacturer: "Mobility Print for Linux"
*Product: "(Mobility Print Cloud)"
*ModelName: "Mobility Print Cloud"
*ShortNickName: "Mobility Print Cloud"
*NickName: "Mobility Print Cloud"
*PSVersion: "(3010.000) 0"
*LanguageLevel: "3"
*FileSystem: False
*cupsFilter2: "application/pdf application/pdf 0 -"
*Throughput: "1"
"#,
    );
    writeln!(
        ppd,
        "*ColorDevice: {}",
        if can_color { "True" } else { "False" }
    )
    .unwrap();
    for option in ["PageSize", "PageRegion"] {
        writeln!(ppd, "*OpenUI *{option}: PickOne\n*OrderDependency: 10 AnySetup *{option}\n*Default{option}: {}", default.key).unwrap();
        for media in &paper {
            let width = f64::from(media.width) * 72.0 / 25_400.0;
            let height = f64::from(media.height) * 72.0 / 25_400.0;
            writeln!(
                ppd,
                "*{option} {}/{}: \"<</PageSize [{width:.2} {height:.2}]>>setpagedevice\"",
                media.key, media.title
            )
            .unwrap();
        }
        writeln!(ppd, "*CloseUI: *{option}").unwrap();
    }
    writeln!(
        ppd,
        "*DefaultImageableArea: {}\n*DefaultPaperDimension: {}",
        default.key, default.key
    )
    .unwrap();
    for media in &paper {
        let width = f64::from(media.width) * 72.0 / 25_400.0;
        let height = f64::from(media.height) * 72.0 / 25_400.0;
        writeln!(ppd, "*ImageableArea {}: \"0 0 {width:.2} {height:.2}\"\n*PaperDimension {}: \"{width:.2} {height:.2}\"", media.key, media.key).unwrap();
    }
    if can_color {
        ppd.push_str(
            r#"*OpenUI *ColorModel/Color Mode: PickOne
*DefaultColorModel: Auto
*ColorModel Auto/Automatic: ""
*ColorModel Gray/Grayscale: "<</ProcessColorModel /DeviceGray>>setpagedevice"
*ColorModel RGB/Color: "<</ProcessColorModel /DeviceRGB>>setpagedevice"
*CloseUI: *ColorModel
"#,
        );
    }
    if long_edge || short_edge {
        ppd.push_str(
            r#"*OpenUI *Duplex/Two-sided Printing: PickOne
*DefaultDuplex: None
*Duplex None/Off: "<</Duplex false>>setpagedevice"
"#,
        );
        if long_edge {
            ppd.push_str("*Duplex DuplexNoTumble/Long Edge: \"<</Duplex true /Tumble false>>setpagedevice\"\n");
        }
        if short_edge {
            ppd.push_str(
                "*Duplex DuplexTumble/Short Edge: \"<</Duplex true /Tumble true>>setpagedevice\"\n",
            );
        }
        ppd.push_str("*CloseUI: *Duplex\n");
    }
    ppd
}
