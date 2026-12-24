//! Looking at files beside each other, and the files themselves for the browser: only pictures,
//! sound and video, only what is in the index and on this machine, and only for those signed in.

use std::fmt::Write;
use std::path::Path;

use nasdedup_controller::app::beside::{Beside, BesideFile, MediaKind};
use nasdedup_controller::peek::{self, Peek};

use super::clean::{of_file, short};
use super::http::{Answer, Ask};
use super::page::{self, encode, escape, framed, path, Frame};
use super::{message, Page};

/// The most that goes out in one piece. A browser asks for the rest of a film itself.
const PIECE: u64 = 4 << 20;
/// And of a picture, which it wants as a whole.
const WHOLE: u64 = 96 << 20;

/// What a browser is told a file is, by its ending. Nothing it could run is among them.
fn kind_of(name: &str) -> Option<&'static str> {
    let end = name.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match end.as_str() {
        "jpg" | "jpeg" | "jfif" | "jpe" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "avif" => "image/avif",
        "heic" | "heif" => "image/heic",
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "m4a" | "m4b" => "audio/mp4",
        "aac" => "audio/aac",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "wav" => "audio/wav",
        "mp4" | "m4v" | "mov" => "video/mp4",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        _ => return None,
    })
}

/// `bytes=100-` or `bytes=100-199`: where it begins, and how much is wanted.
fn part_wanted(range: &str, size: u64) -> Option<(u64, u64)> {
    let (from, to) = range.strip_prefix("bytes=")?.split_once('-')?;
    let (from, to) = match (from.parse::<u64>().ok(), to.parse::<u64>().ok()) {
        (Some(from), to) => (from, to.unwrap_or(u64::MAX)),
        (None, Some(last)) => (size.saturating_sub(last), u64::MAX),
        _ => return None,
    };
    let end = to.saturating_add(1).min(size);
    (from < end).then(|| (from, end - from))
}

fn place(query: &str) -> Option<(String, String)> {
    Some((
        page::query_value(query, "v")?,
        page::query_value(query, "p")?,
    ))
}

/// One file, or a piece of it.
pub fn file(index: &Path, ask: &Ask, query: &str) -> Answer {
    let gone = || message(404, "This file is not here any more.");
    let Some((volume, file)) = place(query) else {
        return gone();
    };
    let Some(kind) = kind_of(&file) else {
        return message(415, "A browser cannot show this kind of file.");
    };
    let mut peek = match Peek::open(index, &volume, &file) {
        Ok(Some(peek)) => peek,
        Ok(None) => return gone(),
        Err(f) => {
            log::warn!("a file could not be shown: {}", f.message);
            return gone();
        }
    };
    let size = peek.size;
    let range = ask.header("Range");
    let (status, from, most) = match range.map(|r| part_wanted(r, size)) {
        Some(None) => {
            let whole = format!("bytes */{size}");
            return message(416, "There is no such part.").with("Content-Range", whole);
        }
        Some(Some((from, most))) => (206, from, most.min(PIECE)),
        None if size > WHOLE => return message(413, "This file is too large to show as a whole."),
        None => (200, 0, size),
    };
    match peek.read(from, most) {
        Ok(bytes) => {
            let last = (from + bytes.len() as u64).saturating_sub(1);
            let answer = Answer::bytes(status, kind, bytes).with("Accept-Ranges", "bytes".into());
            match status {
                206 => answer.with("Content-Range", format!("bytes {from}-{last}/{size}")),
                _ => answer,
            }
        }
        Err(f) => {
            log::warn!("a file could not be shown: {}", f.message);
            gone()
        }
    }
}

pub fn tiny(index: &Path, query: &str) -> Answer {
    let found = place(query).and_then(|(v, p)| peek::tiny(index, &v, &p).ok().flatten());
    match found {
        Some(bytes) => Answer::bytes(200, "image/bmp", bytes),
        None => message(404, "There is no small copy of it."),
    }
}

/// A list of one, which a player such as VLC opens. Paths are as the user has them written.
pub fn playlist(shown: &str) -> Answer {
    let line: String = shown.chars().filter(|c| !c.is_control()).collect();
    Answer::new(
        200,
        "audio/x-mpegurl; charset=utf-8",
        format!("#EXTM3U\r\n{line}\r\n"),
    )
    .with(
        "Content-Disposition",
        "attachment; filename=\"play.m3u8\"".into(),
    )
}

fn seen(index: &Path, f: &BesideFile) -> String {
    let of = of_file(&f.volume_id, &f.path);
    let name = escape(&f.name);
    let here = peek::is_here(index, &f.volume_id, &f.path) && kind_of(&f.name).is_some();
    match (f.kind, here) {
        (MediaKind::Picture, true) => format!(
            "<a href=\"/file?{of}\"><img src=\"/file?{of}\" alt=\"{name}: this browser cannot show it\" \
             loading=\"lazy\"></a>"
        ),
        (MediaKind::Picture, false) => format!(
            "<img class=\"tiny\" src=\"/tiny?{of}\" alt=\"\"><p class=\"soft\">Only a very small copy \
             is kept here of it.</p>"
        ),
        (MediaKind::Sound, true) => {
            format!("<audio controls preload=\"none\" src=\"/file?{of}\"></audio>")
        }
        (MediaKind::Video, true) => {
            // From the same moment of each, since films begin black.
            let at = f.seconds / 3;
            format!("<video controls preload=\"metadata\" src=\"/file?{of}#t={at}\"></video>")
        }
        _ => "<p class=\"soft\">It cannot be played on this page.</p>".into(),
    }
}

/// Files beside each other, with what can be said of them.
pub fn beside(f: &Frame<'_>, index: &Path, which: Page, key: &str, b: &Beside) -> String {
    let back = page::name(which);
    let mut out = format!("<p><a href=\"/{back}\">Back</a></p>");
    out.push_str(&page::path_choice(f));
    if let Some((one, other)) = &b.question {
        let kind = match which {
            Page::SongVersions => "songs",
            Page::VideoVersions => "videos",
            _ => "photos",
        };
        let _ = write!(
            out,
            "<form class=\"choice\" method=\"post\" action=\"/{kind}/answer\">Are they the same? \
             <input type=\"hidden\" name=\"of\" value=\"{}|{}\">\
             <button name=\"same\" value=\"yes\">Same</button>\
             <button name=\"same\" value=\"no\">Different</button></form>",
            escape(one),
            escape(other)
        );
    }
    out.push_str("<div class=\"beside\">");
    for file in &b.files {
        let _ = write!(
            out,
            "<section><h2>{}{}</h2>{}<dl>",
            path(&file.name),
            if file.best {
                " <small>The best one</small>"
            } else {
                ""
            },
            seen(index, file)
        );
        for (what, value) in &file.facts {
            let _ = write!(out, "<dt>{what}</dt><dd>{}</dd>", escape(value));
        }
        let _ = write!(
            out,
            "<dt>Path</dt><dd><code>{}</code></dd></dl>",
            path(&file.shown)
        );
        if file.kind != MediaKind::Picture {
            let _ = write!(
                out,
                "<p><a href=\"/play?page={back}&amp;of={}&amp;{}\">Open in a player such as VLC</a></p>",
                encode(key),
                of_file(&file.volume_id, &file.path)
            );
        }
        if let Some(key) = &file.offered {
            let _ = write!(
                out,
                "<form method=\"post\" action=\"/lists/add\"><input type=\"hidden\" name=\"page\" \
                 value=\"{back}\"><input type=\"hidden\" name=\"k\" value=\"{}\">\
                 <button>Put this one on the cleanup list</button></form>",
                short(key)
            );
        }
        out.push_str("</section>");
    }
    out.push_str("</div>");
    framed(f, back, &b.title, &out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_part_of_a_file_is_asked_for_as_browsers_do() {
        assert_eq!(part_wanted("bytes=0-", 10), Some((0, 10)));
        assert_eq!(part_wanted("bytes=3-5", 10), Some((3, 3)));
        assert_eq!(part_wanted("bytes=8-99", 10), Some((8, 2)));
        assert_eq!(part_wanted("bytes=-4", 10), Some((6, 4)));
        for bad in ["bytes=10-", "bytes=5-3", "bytes=-", "0-3", "bytes=a-b", ""] {
            assert_eq!(part_wanted(bad, 10), None, "{bad}");
        }
        assert_eq!(
            part_wanted("bytes=0-18446744073709551615", 10),
            Some((0, 10))
        );
    }

    #[test]
    fn nothing_a_browser_could_run_is_served() {
        for name in [
            "a.html",
            "a.svg",
            "a.js",
            "a.pdf",
            "a.xml",
            "jpg",
            "a.jpg.exe",
        ] {
            assert_eq!(kind_of(name), None, "{name}");
        }
        assert_eq!(kind_of("A.JPG"), Some("image/jpeg"));
    }
}
