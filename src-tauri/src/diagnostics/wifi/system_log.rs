use super::analysis::Marker;
use serde::Deserialize;
use time::{OffsetDateTime, macros::format_description};

#[derive(Deserialize)]
struct Entry<'a> {
    timestamp: &'a str,
    #[serde(rename = "eventMessage")]
    message: String,
}

fn parse(line: &[u8]) -> Option<(u64, Marker)> {
    let entry: Entry<'_> = serde_json::from_slice(line).ok()?;
    let message = entry.message.to_ascii_lowercase();
    let kind = if message.contains("arming if monitor timer") && message.contains("awdl") {
        Marker::Start
    } else if message.contains("disable awdl 0") {
        Marker::Stop
    } else if message.contains("awdlstatedump: awdl up time:") {
        Marker::Active
    } else if message.contains("received requestid")
        && message.contains("com.apple.universalcontrol")
    {
        Marker::Incoming
    } else if message.contains("awdl browser start -- triggered by: universalcontrol") {
        Marker::Local
    } else {
        return None;
    };
    let format = format_description!(
        "[year]-[month]-[day] [hour]:[minute]:[second].[subsecond][offset_hour sign:mandatory][offset_minute]"
    );
    let date = OffsetDateTime::parse(entry.timestamp, format).ok()?;
    Some((
        u64::try_from(date.unix_timestamp_nanos() / 1_000_000).ok()?,
        kind,
    ))
}

#[cfg(target_os = "macos")]
pub(super) fn read() -> Result<Vec<(u64, Marker)>, String> {
    use std::{
        io::Read,
        process::{Command, Stdio},
        thread,
        time::{Duration, Instant},
    };

    const FILTER: &str = r#"
        (process == "kernel" AND eventMessage CONTAINS[c] "awdl" AND (
            eventMessage CONTAINS[c] "Arming IF monitor timer" OR
            eventMessage CONTAINS[c] "disable AWDL 0" OR
            eventMessage CONTAINS[c] "AWDLStateDump: AWDL up time:"))
        OR (process == "rapportd" AND (
            (eventMessage CONTAINS[c] "Received requestID" AND eventMessage CONTAINS[c] "com.apple.universalcontrol")
            OR eventMessage CONTAINS[c] "AWDL browser start -- triggered by: UniversalControl"))
    "#;
    const LIMIT: u64 = 4 * 1024 * 1024;
    const ERROR: &str =
        "Could not read AWDL events from macOS. You can still save the input report.";
    let mut child = Command::new("/usr/bin/log")
        .args([
            "show",
            "--last",
            "16m",
            "--style",
            "ndjson",
            "--predicate",
            FILTER,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| ERROR)?;
    let stdout = child.stdout.take().expect("piped log output");
    let reader = thread::Builder::new()
        .name("wifi-log-reader".into())
        .spawn(move || {
            let mut data = Vec::new();
            stdout.take(LIMIT + 1).read_to_end(&mut data)?;
            Ok::<_, std::io::Error>(data)
        });
    let start = Instant::now();
    let result = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if reader.is_ok() && start.elapsed() < Duration::from_secs(15) => {
                thread::sleep(Duration::from_millis(40));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    let data = reader
        .map_err(|_| ERROR)?
        .join()
        .map_err(|_| ERROR)?
        .map_err(|_| ERROR)?;
    if !result || data.len() as u64 > LIMIT {
        return Err(ERROR.into());
    }
    let markers: Vec<_> = data
        .split(|&byte| byte == b'\n')
        .filter_map(parse)
        .collect();
    if markers.is_empty() && data.windows(14).any(|s| s == b"\"eventMessage\"") {
        return Err(
            "macOS returned unrecognized Wi-Fi events. Save the input report for review.".into(),
        );
    }
    Ok(markers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_events_leave_the_parser_and_offsets_are_respected() {
        let line = |message: &str| {
            serde_json::to_vec(&serde_json::json!({
                "timestamp":"2026-12-14 14:06:41.812709+0300", "eventMessage":message,
                "unrelated":"private",
            }))
            .unwrap()
        };
        let (at, kind) = parse(&line("awdl0: enableAWDL: Arming IF monitor timer")).unwrap();
        assert_eq!(kind, Marker::Start);
        assert_eq!(at, 1_797_246_401_812);
        assert_eq!(
            parse(&line(
                "Received requestID com.apple.universalcontrol from peer"
            )),
            Some((at, Marker::Incoming))
        );
        assert_eq!(
            parse(&line("AWDLStateDump: AWDL up time: 12 Secs")),
            Some((at, Marker::Active))
        );
        assert_eq!(parse(&line("disable AWDL 0")), Some((at, Marker::Stop)));
        assert_eq!(
            parse(&line(
                "AWDL browser start -- triggered by: UniversalControl"
            )),
            Some((at, Marker::Local))
        );
        assert_eq!(parse(&line("Arming IF monitor timer")), None);
        assert_eq!(parse(&line("awdl0 status active")), None);
        assert_eq!(parse(b"not JSON"), None);
    }
}
