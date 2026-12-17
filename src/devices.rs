use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{collections::HashMap, time::Duration};
use tokio::{process::Command, time::timeout};

#[derive(Deserialize)]
struct AudioServer {
    default_sink_name: Option<String>,
    default_source_name: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Sink {
    name: String,
    description: String,
    monitor_source: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Source {
    name: String,
    description: String,
    #[serde(skip_deserializing)]
    monitor_of: Option<String>,
}

#[derive(Serialize)]
struct Devices {
    default_sink: Option<String>,
    default_source: Option<String>,
    default_monitor: Option<String>,
    sinks: Vec<Sink>,
    sources: Vec<Source>,
}

pub async fn run(json: bool) -> Result<()> {
    let (server, sinks, sources) = tokio::try_join!(
        query(&["info"]),
        query(&["list", "sinks"]),
        query(&["list", "sources"])
    )?;
    let devices = describe(server, sinks, sources);
    if json {
        println!("{}", serde_json::to_string_pretty(&devices)?);
    } else {
        println!("Playback sinks");
        if devices.sinks.is_empty() {
            println!("  None");
        }
        for sink in &devices.sinks {
            let label = if devices.default_sink.as_deref() == Some(&sink.name) {
                " [default playback]"
            } else {
                ""
            };
            println!(
                "  {}{label}  {}",
                visible(&sink.name),
                visible(&sink.description)
            );
        }
        println!("\nCapture sources (use these names with --source)");
        if devices.sources.is_empty() {
            println!("  None");
        }
        for source in &devices.sources {
            let mut labels = Vec::new();
            if devices.default_source.as_deref() == Some(&source.name) {
                labels.push("default input".to_owned());
            }
            if devices.default_monitor.as_deref() == Some(&source.name) {
                labels.push("default playback monitor".to_owned());
            }
            if let Some(sink) = &source.monitor_of {
                labels.push(format!("monitor of {}", visible(sink)));
            }
            let label = if labels.is_empty() {
                String::new()
            } else {
                format!(" [{}]", labels.join(", "))
            };
            println!(
                "  {}{label}  {}",
                visible(&source.name),
                visible(&source.description)
            );
        }
    }
    Ok(())
}

fn describe(
    server: AudioServer,
    mut sinks: Vec<Sink>,
    mut sources: Vec<Source>,
) -> Devices {
    sinks.sort_by(|a, b| a.name.cmp(&b.name));
    sources.sort_by(|a, b| a.name.cmp(&b.name));
    let monitors: HashMap<_, _> = sinks
        .iter()
        .filter_map(|sink| {
            Some((sink.monitor_source.as_deref()?, sink.name.as_str()))
        })
        .collect();
    for source in &mut sources {
        source.monitor_of =
            monitors.get(source.name.as_str()).map(ToString::to_string);
    }
    let default_monitor = sinks
        .iter()
        .find(|sink| server.default_sink_name.as_deref() == Some(&sink.name))
        .and_then(|sink| sink.monitor_source.clone());
    Devices {
        default_sink: server.default_sink_name,
        default_source: server.default_source_name,
        default_monitor,
        sinks,
        sources,
    }
}

async fn query<T: DeserializeOwned>(args: &[&str]) -> Result<T> {
    let output = timeout(
        Duration::from_secs(5),
        Command::new("pactl")
            .arg("--format=json")
            .args(args)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .context("audio server query timed out")?
    .context("run pactl to query the local audio server")?;
    ensure!(
        output.status.success(),
        "pactl {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    serde_json::from_slice(&output.stdout)
        .with_context(|| format!("decode pactl {} output", args.join(" ")))
}

fn visible(text: &str) -> String {
    text.chars().filter(|ch| !ch.is_control()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_input_and_playback_monitor_are_independent() {
        let server = serde_json::from_str(
            r#"{"default_sink_name":"speakers","default_source_name":"mic"}"#,
        )
        .unwrap();
        let sinks = serde_json::from_str(r#"[{"name":"speakers","description":"Speakers","monitor_source":"desk.capture"}]"#).unwrap();
        let sources = serde_json::from_str(r#"[{"name":"mic","description":"Microphone"},{"name":"desk.capture","description":"Playback"}]"#).unwrap();
        let devices = describe(server, sinks, sources);
        assert_eq!(devices.default_source.as_deref(), Some("mic"));
        assert_eq!(devices.default_monitor.as_deref(), Some("desk.capture"));
        assert_eq!(devices.sources[0].monitor_of.as_deref(), Some("speakers"));
        assert_eq!(devices.sources[1].monitor_of, None);
    }
}
