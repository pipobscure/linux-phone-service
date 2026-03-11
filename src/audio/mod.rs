use anyhow::{Context, Result};
use tokio::process::Command;
use tracing::{debug, info, warn};

/// Holds enough state to undo the audio links when the call ends.
#[derive(Debug, Clone)]
pub struct AudioSession {
    /// pw-link --id values for each link we created.
    pub link_ids: Vec<u32>,
    /// UID of the user whose PipeWire instance we connected to.
    pub uid: u32,
}

/// Connect the modem's audio node (via PipeWire) to the default sink/source.
///
/// Returns an `AudioSession` that should be passed to [`disconnect_modem_audio`]
/// when the call terminates.
pub async fn connect_modem_audio(modem_path: &str, uid: u32) -> Result<AudioSession> {
    info!(modem_path, uid, "setting up PipeWire audio for call");

    // Locate modem capture/playback node names.
    let modem_nodes = find_modem_nodes(uid).await?;
    if modem_nodes.is_empty() {
        anyhow::bail!("no PipeWire modem audio nodes found");
    }

    let default_sink = get_default_sink(uid).await?;
    let default_source = get_default_source(uid).await?;

    debug!(
        ?modem_nodes,
        default_sink,
        default_source,
        "linking modem audio nodes"
    );

    let mut link_ids: Vec<u32> = Vec::new();

    // For each modem node, try to link it to/from the default sink/source.
    for node in &modem_nodes {
        // modem capture → default sink
        match pw_link(uid, node, &default_sink).await {
            Ok(id) => link_ids.push(id),
            Err(e) => warn!("pw-link {} → {}: {:#}", node, default_sink, e),
        }
        // default source → modem playback
        match pw_link(uid, &default_source, node).await {
            Ok(id) => link_ids.push(id),
            Err(e) => warn!("pw-link {} → {}: {:#}", default_source, node, e),
        }
    }

    if link_ids.is_empty() {
        // Try pactl loopback as a fallback.
        warn!("pw-link failed; falling back to pactl loopback");
        if let Err(e) = pactl_loopback(uid).await {
            warn!("pactl loopback also failed: {:#}", e);
        }
    }

    Ok(AudioSession { link_ids, uid })
}

/// Remove all PipeWire links created during the call.
pub async fn disconnect_modem_audio(session: AudioSession) -> Result<()> {
    info!(uid = session.uid, link_ids = ?session.link_ids, "tearing down PipeWire audio");

    let env = pipewire_env(session.uid);
    for id in &session.link_ids {
        let status = Command::new("pw-link")
            .args(["--disconnect", &id.to_string()])
            .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .status()
            .await;
        if let Err(e) = status {
            warn!(id, "pw-link --disconnect failed: {:#}", e);
        }
    }

    Ok(())
}

// ── Private helpers ──────────────────────────────────────────────────────────

/// Build the env vars needed to talk to the right user's PipeWire daemon.
fn pipewire_env(uid: u32) -> Vec<(String, String)> {
    vec![
        (
            "PIPEWIRE_REMOTE".to_string(),
            format!("/run/user/{}/pipewire-0", uid),
        ),
        (
            "XDG_RUNTIME_DIR".to_string(),
            format!("/run/user/{}", uid),
        ),
    ]
}

/// Run `pw-dump` and find node names that look like modem audio nodes.
async fn find_modem_nodes(uid: u32) -> Result<Vec<String>> {
    let env = pipewire_env(uid);
    let output = Command::new("pw-dump")
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .output()
        .await
        .context("run pw-dump")?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut nodes = Vec::new();

    // Parse the JSON array that pw-dump emits.
    if let Ok(json) = serde_json::from_str::<serde_json::Value>(&stdout) {
        if let Some(arr) = json.as_array() {
            for obj in arr {
                let obj_type = obj
                    .pointer("/type")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                if obj_type != "PipeWire:Interface:Node" {
                    continue;
                }
                let node_name = obj
                    .pointer("/info/props/node.name")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_lowercase();
                if node_name.contains("modem")
                    || node_name.contains("modemmanager")
                    || node_name.contains("wwan")
                {
                    nodes.push(node_name);
                }
            }
        }
    }

    Ok(nodes)
}

/// Ask PipeWire for the default sink node name.
async fn get_default_sink(uid: u32) -> Result<String> {
    get_pw_default("output", uid).await
}

/// Ask PipeWire for the default source node name.
async fn get_default_source(uid: u32) -> Result<String> {
    get_pw_default("input", uid).await
}

async fn get_pw_default(direction: &str, uid: u32) -> Result<String> {
    let env = pipewire_env(uid);
    let output = Command::new("pw-metadata")
        .args(["0", &format!("default.audio.{}", direction)])
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .output()
        .await
        .context("run pw-metadata")?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    // Output looks like:
    //   Found "default.audio.sink" = "{ \"name\": \"alsa_output.pci...\" }" ...
    // Extract the name value.
    for line in stdout.lines() {
        if line.contains(&format!("default.audio.{}", direction)) {
            if let Some(start) = line.find("\"name\":") {
                let rest = &line[start + 8..];
                if let Some(name_start) = rest.find('"') {
                    let rest2 = &rest[name_start + 1..];
                    if let Some(name_end) = rest2.find('"') {
                        return Ok(rest2[..name_end].to_string());
                    }
                }
            }
        }
    }

    anyhow::bail!("could not determine default audio {} node", direction)
}

/// Link two nodes with pw-link and return the assigned link id.
async fn pw_link(uid: u32, output_node: &str, input_node: &str) -> Result<u32> {
    let env = pipewire_env(uid);
    let output = Command::new("pw-link")
        .args([output_node, input_node])
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .output()
        .await
        .context("run pw-link")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("pw-link failed: {}", stderr.trim());
    }

    // pw-link prints the link id on stdout when linking succeeds.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let id: u32 = stdout.trim().parse().unwrap_or(0);
    Ok(id)
}

/// Create a PulseAudio loopback module as a fallback for environments without
/// native PipeWire node linking support.
async fn pactl_loopback(uid: u32) -> Result<()> {
    let runtime_dir = format!("/run/user/{}", uid);
    let output = Command::new("pactl")
        .args(["load-module", "module-loopback"])
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .output()
        .await
        .context("run pactl")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("pactl failed: {}", stderr.trim());
    }

    Ok(())
}
