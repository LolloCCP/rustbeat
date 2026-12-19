//! `/sc song name` in the search looks on SoundCloud. yt-dlp finds and fetches the songs, as
//! SoundCloud's own API keys are only for paid Artist Pro accounts, and the player for one's own
//! files plays them. It stands between the window and the Spotify players and passes on the rest.

use std::{path::PathBuf, process::Stdio, sync::Arc};

use librespot_core::cache::Cache;
use serde_json::Value;
use tokio::{process::Command, sync::mpsc, task::JoinHandle};

use crate::{
    backend::{Cmd, Emit, Event, Row},
    local::{self, Player},
    settings::Shared,
    speaker::OUTPUT_CHECK,
};

pub const PREFIX: &str = "/sc ";
const URI: &str = "soundcloud:";
const RESULTS: usize = 20;
const MISSING: &str = "SoundCloud needs yt-dlp. Install it with “winget install yt-dlp” and restart Rustbeat.";

/// A file fetched to play, with its title, artist and length.
type Fetched = Result<(String, String, String, u32), String>;

pub async fn between(mut rx: mpsc::UnboundedReceiver<Cmd>, tx: mpsc::UnboundedSender<Cmd>, emit: Emit, data_dir: PathBuf, shared: Arc<Shared>) {
    let dir = data_dir.join("soundcloud");
    let mut volume = Cache::new(None, Some(&data_dir), None, None).ok().and_then(|c| c.volume()).unwrap_or(u16::MAX / 2);
    let mut player: Option<Player> = None;
    let mut fetching: Option<JoinHandle<Fetched>> = None;
    let mut searching: Option<JoinHandle<()>> = None;
    let mut end_check = tokio::time::interval(local::END_CHECK);
    let mut output_check = tokio::time::interval(OUTPUT_CHECK);
    loop {
        tokio::select! {
            () = tx.closed() => return,
            _ = end_check.tick(), if player.is_some() => player.as_mut().expect("checked").follow_up(),
            _ = output_check.tick(), if player.is_some() => player.as_mut().expect("checked").follow_output().await,
            done = async { fetching.as_mut().expect("checked").await }, if fetching.is_some() => {
                fetching = None;
                match done.unwrap_or_else(|e| Err(e.to_string())) {
                    Ok((path, title, artist, ms)) => {
                        let mut p = Player::new(emit.clone(), shared.clone(), volume);
                        p.play_file(path, title, artist, ms);
                        player = Some(p);
                    }
                    Err(e) => emit(Event::Status(e)),
                }
            }
            cmd = rx.recv() => match cmd {
                None => return,
                // The search runs as one types: only the last one may show.
                Some(Cmd::Search(q)) if q.starts_with(PREFIX) => {
                    let emit = emit.clone();
                    searching.take().inspect(JoinHandle::abort);
                    searching = Some(tokio::spawn(async move { search(q[PREFIX.len()..].trim(), &emit).await }));
                }
                Some(Cmd::Play { track, .. }) if track.starts_with(URI) => {
                    let _ = tx.send(Cmd::Pause);
                    // shortcut: only the last song is kept, fetch ahead if the wait between songs bothers.
                    player = None;
                    let _ = std::fs::remove_dir_all(&dir);
                    emit(Event::Status("Fetching from SoundCloud…".into()));
                    fetching.take().inspect(JoinHandle::abort);
                    fetching = Some(tokio::spawn(fetch(track[URI.len()..].to_owned(), dir.clone())));
                }
                Some(Cmd::Enqueue(uri)) if uri.starts_with(URI) => emit(Event::Status("SoundCloud songs can only be played, not queued.".into())),
                Some(Cmd::Lyrics(uri)) if uri.starts_with(dir.to_str().unwrap_or(URI)) => {
                    emit(Event::Lyrics { uri, synced: false, lines: vec![], note: "No lyrics for SoundCloud songs" });
                }
                Some(Cmd::Volume(v)) => {
                    volume = v;
                    if let Some(p) = &mut player {
                        p.command(Cmd::Volume(v));
                    }
                    let _ = tx.send(Cmd::Volume(v));
                }
                Some(cmd @ (Cmd::Toggle | Cmd::Resume | Cmd::Pause | Cmd::Next | Cmd::Prev | Cmd::Seek(_) | Cmd::Repeat(_))) if player.is_some() => {
                    player.as_mut().expect("checked").command(cmd);
                }
                Some(cmd) => {
                    if matches!(cmd, Cmd::Search(_) | Cmd::Browse { .. } | Cmd::Liked | Cmd::Queue) {
                        searching.take().inspect(JoinHandle::abort);
                    }
                    // Spotify plays again.
                    if matches!(cmd, Cmd::Play { .. } | Cmd::Enqueue(_) | Cmd::JoinJam(_) | Cmd::Restart | Cmd::Logout) {
                        player = None;
                        fetching.take().inspect(JoinHandle::abort);
                    }
                    if tx.send(cmd).is_err() {
                        return;
                    }
                }
            },
        }
    }
}

fn yt_dlp() -> Command {
    let mut command = Command::new("yt-dlp");
    // No console window flashing up.
    command.creation_flags(0x0800_0000).stdin(Stdio::null()).kill_on_drop(true);
    command
}

async fn run(command: &mut Command) -> Result<String, String> {
    match command.output().await {
        Ok(out) if out.status.success() => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
        Ok(out) => Err(format!("SoundCloud: {}", String::from_utf8_lossy(&out.stderr).lines().rfind(|l| !l.is_empty()).unwrap_or("yt-dlp failed"))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(MISSING.into()),
        Err(e) => Err(format!("yt-dlp could not start: {e}")),
    }
}

async fn search(query: &str, emit: &Emit) {
    emit(Event::List { title: format!("SoundCloud results for “{query}”"), context: format!("{URI}search:{query}") });
    match run(yt_dlp().args(["--flat-playlist", "-j", "--no-warnings"]).arg(format!("scsearch{RESULTS}:{query}"))).await {
        Ok(out) => emit(Event::Rows(rows(&out))),
        Err(e) => emit(Event::Status(e)),
    }
    emit(Event::ListDone);
}

/// yt-dlp's lines, one song each.
fn rows(out: &str) -> Vec<Row> {
    let row = |s: Value| {
        Some(Row {
            uri: format!("{URI}{}", s["webpage_url"].as_str()?),
            title: s["title"].as_str()?.to_owned(),
            artist: s["uploader"].as_str().unwrap_or_default().to_owned(),
            duration_ms: (s["duration"].as_f64().unwrap_or(0.) * 1000.) as u32,
            ..Default::default()
        })
    };
    out.lines().filter_map(|l| row(serde_json::from_str(l).ok()?)).collect()
}

async fn fetch(url: String, dir: PathBuf) -> Fetched {
    let audio = dir.join("%(id)s").join("audio.%(ext)s");
    let cover = dir.join("%(id)s").join("cover.%(ext)s");
    let out = run(yt_dlp()
        .args(["-q", "--no-warnings", "--no-playlist", "-f", "bestaudio", "--write-thumbnail"])
        .args(["--print", "after_move:filepath", "--print", "after_move:title", "--print", "after_move:uploader", "--print", "after_move:duration"])
        .arg("-o").arg(audio)
        .arg("-o").arg(format!("thumbnail:{}", cover.display()))
        .arg("--").arg(url))
    .await?;
    let mut lines = out.lines().map(str::to_owned);
    let mut next = || lines.next().unwrap_or_default();
    let (path, title, artist, seconds) = (next(), next(), next(), next());
    Ok((path, title, artist, (seconds.parse::<f64>().unwrap_or(0.) * 1000.) as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_lines_become_rows() {
        let out = concat!(
            r#"{"webpage_url": "https://soundcloud.com/a/b", "title": "Song", "uploader": "Ann", "duration": 196.2}"#, "\n",
            r#"{"title": "no link"}"#, "\n",
            "WARNING: not json\n",
        );
        assert_eq!(rows(out), [Row { uri: "soundcloud:https://soundcloud.com/a/b".into(), title: "Song".into(), artist: "Ann".into(), duration_ms: 196200, ..Default::default() }]);
    }

    #[tokio::test]
    #[ignore = "needs yt-dlp and the network"]
    async fn a_song_is_found_fetched_and_decodes() {
        let found = run(yt_dlp().args(["--flat-playlist", "-j", "scsearch1:lil peep falling down"])).await.unwrap();
        let url = rows(&found)[0].uri[URI.len()..].to_owned();
        let dir = std::env::temp_dir().join(format!("rustbeat-sc-{}", std::process::id()));
        let (path, title, _, ms) = fetch(url, dir.clone()).await.unwrap();
        assert!(!title.is_empty() && ms > 0);
        assert!(std::path::Path::new(&path).with_file_name("cover.jpg").exists());
        let mut decoder = rodio::Decoder::try_from(std::fs::File::open(&path).unwrap()).unwrap();
        assert!(decoder.by_ref().take(44100).filter(|s| *s != 0.).count() > 1000, "silent");
        rodio::Source::try_seek(&mut decoder, std::time::Duration::from_secs(120)).unwrap();
        assert!(decoder.take(44100).filter(|s| *s != 0.).count() > 1000, "silent after seeking");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
