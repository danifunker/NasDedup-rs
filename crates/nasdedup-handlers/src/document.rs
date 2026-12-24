//! Documents: their words, whatever they were written with.
//!
//! PDF goes through the `pdf-extract` crate, which needs the whole file in memory, so one
//! over [`LARGEST_PDF`] is left alone. All others are read here, a piece at a time: the
//! formats of Office and OpenDocument and e-books are ZIP files with XML in them, old
//! Word, Excel and PowerPoint files are read from their own streams, and RTF, HTML and
//! plain text are text with more or less around it.
//!
//! A scanned page is a picture. A document of such has no words, and is noted so.

use std::collections::BTreeMap;
use std::io::{self, Read, SeekFrom, Write};

use anyhow::{bail, ensure, Context, Result};
use nasdedup_core::documents::Reader;
use nasdedup_core::handler::{Confidence, Handler, IndexCtx, ReadSeek};

const LARGEST_PDF: u64 = 200 << 20;
/// A larger text file is a log or data.
const LARGEST_TEXT: u64 = 16 << 20;
/// Bytes of text taken from one document; no real one is near it, but an XML bomb may be.
const LARGEST: u64 = 256 << 20;

const TEXTS: &[&str] = &["txt", "md", "markdown", "rst", "tex"];
const PACKED: &[(&str, &str)] = &[
    ("docx", "Word"),
    ("docm", "Word"),
    ("dotx", "Word"),
    ("xlsx", "Excel"),
    ("xlsm", "Excel"),
    ("pptx", "PowerPoint"),
    ("pptm", "PowerPoint"),
    ("ppsx", "PowerPoint"),
    ("odt", "OpenDocument text"),
    ("ods", "OpenDocument sheet"),
    ("odp", "OpenDocument slides"),
    ("epub", "E-book"),
];
const OLD: &[(&str, &str)] = &[
    ("doc", "Word"),
    ("dot", "Word"),
    ("xls", "Excel"),
    ("ppt", "PowerPoint"),
    ("pps", "PowerPoint"),
];

pub struct Document;

fn ending(name: &str) -> String {
    let ending = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    ending.unwrap_or_default()
}

fn named(table: &[(&str, &'static str)], ending: &str) -> Option<&'static str> {
    table.iter().find(|(e, _)| *e == ending).map(|(_, n)| *n)
}

impl Handler for Document {
    fn id(&self) -> &str {
        "document"
    }

    fn version(&self) -> u32 {
        1
    }

    fn holds_files(&self) -> bool {
        false
    }

    fn sniff(&self, head: &[u8], name: &str) -> Confidence {
        let end = ending(name);
        let known = match end.as_str() {
            "pdf" => head.windows(5).take(1024).any(|w| w == b"%PDF-"),
            "rtf" => head.starts_with(b"{\\rtf"),
            "html" | "htm" => is_text(head),
            end if TEXTS.contains(&end) => is_text(head),
            end if named(PACKED, end).is_some() => head.starts_with(b"PK"),
            end if named(OLD, end).is_some() => {
                head.starts_with(&[0xD0, 0xCF, 0x11, 0xE0]) || head.starts_with(b"{\\rtf")
            }
            _ => return Confidence::No,
        };
        match known {
            true => Confidence::Yes,
            false => Confidence::Maybe,
        }
    }

    fn index(&self, src: &mut dyn ReadSeek, name: &str, ctx: &mut dyn IndexCtx) -> Result<()> {
        let size = src.seek(SeekFrom::End(0))?;
        src.rewind()?;
        let mut head = [0; 5];
        let _ = src.read(&mut head)?;
        src.rewind()?;
        let mut reader = Reader::default();
        let (mut title, mut author) = (None, None);
        let end = ending(name);
        let format = match end.as_str() {
            "pdf" => {
                ensure!(size <= LARGEST_PDF, "the PDF is too large to be read");
                let mut all = Vec::with_capacity(size as usize);
                src.read_to_end(&mut all)?;
                pdf(&all, &mut reader, &mut title, &mut author)?;
                "PDF"
            }
            // Word itself writes one now and then.
            _ if &head == b"{\\rtf" => {
                rtf(src, &mut reader)?;
                "RTF"
            }
            "html" | "htm" => {
                ensure!(size <= LARGEST_TEXT, "the text is too large to be compared");
                markup(&mut *src, &mut reader, &HTML)?;
                "HTML"
            }
            end if named(OLD, end).is_some() => {
                old(src, &mut reader)?;
                named(OLD, end).expect("just seen")
            }
            end if named(PACKED, end).is_some() => {
                packed(src, &mut reader, &mut title, &mut author)?;
                named(PACKED, end).expect("just seen")
            }
            _ => {
                ensure!(size <= LARGEST_TEXT, "the text is too large to be compared");
                plain(src, &mut reader)?;
                "Text"
            }
        };
        ctx.emit_look(reader.finish(format, title, author));
        Ok(())
    }
}

/// Text has no zeros, unless each letter takes two bytes and the file says so.
fn is_text(head: &[u8]) -> bool {
    head.starts_with(&[0xFF, 0xFE]) || head.starts_with(&[0xFE, 0xFF]) || !head.contains(&0)
}

// --- letters ------------------------------------------------------------------

/// Turns bytes that come in pieces into text: UTF-8, else Latin 1, or UTF-16 when it says so.
#[derive(Default)]
struct Letters {
    rest: Vec<u8>,
    /// UTF-16, with the high byte first or last.
    wide: Option<bool>,
}

impl Letters {
    fn text(&mut self, data: &[u8], to: &mut dyn FnMut(&str)) {
        self.rest.extend_from_slice(data);
        if let Some(high_first) = self.wide {
            let whole = self.rest.len() / 2 * 2;
            let units = self.rest[..whole].chunks_exact(2);
            let units = units.map(|b| match high_first {
                true => u16::from_be_bytes([b[0], b[1]]),
                false => u16::from_le_bytes([b[0], b[1]]),
            });
            let letters = char::decode_utf16(units);
            to(&letters.map(|c| c.unwrap_or(' ')).collect::<String>());
            self.rest.drain(..whole);
            return;
        }
        let mut from = 0;
        while from < self.rest.len() {
            match std::str::from_utf8(&self.rest[from..]) {
                Ok(text) => {
                    to(text);
                    from = self.rest.len();
                }
                Err(e) => {
                    let good = from + e.valid_up_to();
                    to(std::str::from_utf8(&self.rest[from..good]).unwrap_or_default());
                    let Some(bad) = e.error_len() else {
                        // The letter goes on in the next piece.
                        from = good;
                        break;
                    };
                    for b in &self.rest[good..good + bad] {
                        to((*b as char).encode_utf8(&mut [0; 4]));
                    }
                    from = good + bad;
                }
            }
        }
        self.rest.drain(..from);
    }
}

fn pieces(src: &mut dyn Read, to: &mut dyn FnMut(&[u8]) -> Result<()>) -> Result<()> {
    let mut buf = vec![0; 64 << 10];
    let mut left = LARGEST;
    loop {
        let n = match src.read(&mut buf) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            read => read?,
        };
        if n == 0 {
            return Ok(());
        }
        left = left
            .checked_sub(n as u64)
            .context("it has more text than a document can")?;
        to(&buf[..n])?;
    }
}

fn plain(src: &mut dyn ReadSeek, reader: &mut Reader) -> Result<()> {
    let mut letters = Letters::default();
    let mut first = true;
    pieces(&mut &mut *src, &mut |mut data| {
        if std::mem::take(&mut first) {
            letters.wide = match data {
                [0xFF, 0xFE, ..] => Some(false),
                [0xFE, 0xFF, ..] => Some(true),
                _ => None,
            };
            data = data.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(data);
        }
        letters.text(data, &mut |text| reader.text(text));
        Ok(())
    })
}

// --- XML and HTML --------------------------------------------------------------

/// What of a marked-up text counts.
struct Markup {
    /// Only what is directly in one of these elements; empty for all.
    only: &'static [&'static str],
    /// Not what is in one of these.
    never: &'static [&'static str],
    /// Elements that may stand in the middle of a word. All others end it.
    inside_words: &'static [&'static str],
    /// `<script>` may hold anything, also what looks like a tag.
    html: bool,
}

const HTML: Markup = Markup {
    only: &[],
    never: &["script", "style", "head"],
    inside_words: &[
        "a", "b", "i", "u", "em", "strong", "span", "font", "sup", "sub", "small", "big", "mark",
        "abbr", "wbr",
    ],
    html: true,
};
/// Runs of letters are cut wherever a style, or only the spell checker, had something to say.
const WORD: Markup = Markup {
    only: &["t"],
    never: &[],
    inside_words: &[
        "t",
        "r",
        "rPr",
        "rFonts",
        "b",
        "bCs",
        "i",
        "iCs",
        "u",
        "sz",
        "szCs",
        "lang",
        "color",
        "proofErr",
        "highlight",
        "rStyle",
        "noProof",
        "vertAlign",
        "latin",
        "ea",
        "cs",
        "solidFill",
        "srgbClr",
        "schemeClr",
        "bookmarkStart",
        "bookmarkEnd",
        "hyperlink",
    ],
    html: false,
};
const OPEN: Markup = Markup {
    only: &[],
    never: &[
        "binary-data",
        "tracked-changes",
        "automatic-styles",
        "font-face-decls",
    ],
    inside_words: &[
        "span",
        "a",
        "bookmark",
        "bookmark-start",
        "bookmark-end",
        "soft-page-break",
    ],
    html: false,
};
/// Numbers that stand in the sheet itself. A text is in a list of its own, and its cell has only
/// the place there: such a cell is hidden, see `markup`.
static SHEET: Markup = Markup {
    only: &["v", "t"],
    never: &[],
    inside_words: &[],
    html: false,
};

/// Go through a marked-up text as it comes; only one tag at a time is held.
fn markup(src: &mut dyn Read, reader: &mut Reader, how: &Markup) -> Result<()> {
    /// Longer ones, such as pictures in an attribute, are cut.
    const TAG: usize = 4096;
    let mut letters = Letters::default();
    let mut tag: Option<String> = None;
    let mut text = String::new();
    let mut open: Vec<String> = Vec::new();
    let mut hidden: Option<String> = None;
    let flush = |text: &mut String, open: &[String], hidden: bool, reader: &mut Reader| {
        let counts = how.only.is_empty()
            || open
                .last()
                .is_some_and(|name| how.only.contains(&name.as_str()));
        if counts && !hidden {
            reader.text(&unescape(text));
        }
        text.clear();
    };
    pieces(src, &mut |data| {
        letters.text(data, &mut |piece| {
            for c in piece.chars() {
                let Some(t) = &mut tag else {
                    if c == '<' {
                        tag = Some(String::new());
                    } else {
                        text.push(c);
                        // Not in the middle of an entity.
                        if text.len() > TAG && c.is_whitespace() {
                            flush(&mut text, &open, hidden.is_some(), reader);
                        }
                    }
                    continue;
                };
                let comment = t.starts_with("!--") && !(t.ends_with("--") && t.len() >= 5);
                // In a script it was no tag but "less than".
                if c == '<' && how.html && !comment {
                    t.clear();
                    continue;
                }
                if c != '>' || comment {
                    if t.len() < TAG || comment {
                        t.push(c);
                    }
                    if comment && t.len() > TAG {
                        t.replace_range(3..t.len() - 2, "");
                    }
                    continue;
                }
                let t = tag.take().unwrap_or_default();
                let closing = t.starts_with('/');
                let name = t.trim_start_matches('/');
                let name = name.split(|c: char| c.is_whitespace() || c == '/').next();
                let name = name.unwrap_or_default();
                // Without the prefix that says which standard it is from.
                let name = name.rsplit(':').next().unwrap_or(name);
                let name = if how.html {
                    name.to_lowercase()
                } else {
                    name.to_string()
                };
                if let Some(until) = &hidden {
                    if !(closing && *until == name) {
                        text.clear();
                        continue;
                    }
                }
                flush(&mut text, &open, hidden.is_some(), reader);
                hidden = None;
                if name.starts_with(['!', '?']) {
                    continue;
                }
                if !how.inside_words.contains(&name.as_str()) {
                    reader.end_word();
                }
                if closing {
                    // HTML leaves some open; those are closed with what they are in.
                    if let Some(at) = open.iter().rposition(|n| *n == name) {
                        open.truncate(at);
                    }
                } else if !t.ends_with('/') {
                    let shared = std::ptr::eq(how, &SHEET) && name == "c" && t.contains(" t=\"s\"");
                    if shared || how.never.contains(&name.as_str()) {
                        hidden = Some(name.clone());
                    }
                    if open.len() < 1000 {
                        open.push(name);
                    }
                }
            }
        });
        Ok(())
    })?;
    flush(&mut text, &open, hidden.is_some(), reader);
    reader.end_word();
    Ok(())
}

fn unescape(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains('&') {
        return text.into();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('&') {
        out.push_str(before);
        let name = after.split_once(';').filter(|(name, _)| name.len() <= 10);
        let Some((name, behind)) = name else {
            out.push('&');
            rest = after;
            continue;
        };
        let number = name.strip_prefix('#').and_then(|n| {
            let hex = n.strip_prefix(['x', 'X']);
            let n = hex.map_or_else(|| n.parse(), |h| u32::from_str_radix(h, 16));
            n.ok().and_then(char::from_u32)
        });
        out.push(match name {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ => number.unwrap_or(' '),
        });
        rest = behind;
    }
    out.push_str(rest);
    out.into()
}

// --- ZIP with XML in it ----------------------------------------------------------

fn packed(
    src: &mut dyn ReadSeek,
    reader: &mut Reader,
    title: &mut Option<String>,
    author: &mut Option<String>,
) -> Result<()> {
    let mut zip = zip::ZipArchive::new(src).context("its container is damaged")?;
    // In the order they are read in: slides and chapters by the numbers in their names.
    let mut parts: BTreeMap<(u8, u64, String), &Markup> = BTreeMap::new();
    for name in zip.file_names() {
        let digits: String = name.chars().filter(char::is_ascii_digit).take(12).collect();
        let number = digits.parse().unwrap_or(0);
        let lower = name.to_lowercase();
        let how = match name {
            "word/document.xml" => (0, &WORD),
            "word/footnotes.xml" | "word/endnotes.xml" => (1, &WORD),
            "xl/sharedStrings.xml" => (0, &WORD),
            "content.xml" => (0, &OPEN),
            _ if name.starts_with("ppt/slides/slide") => (0, &WORD),
            _ if name.starts_with("ppt/notesSlides/notes") => (1, &WORD),
            _ if name.starts_with("xl/worksheets/sheet") => (1, &SHEET),
            _ if [".xhtml", ".html", ".htm"]
                .iter()
                .any(|e| lower.ends_with(e)) =>
            {
                (0, &HTML)
            }
            _ => continue,
        };
        parts.insert((how.0, number, name.to_string()), how.1);
    }
    ensure!(
        !parts.is_empty(),
        "it has no text where such a document has it"
    );
    for ((_, _, name), how) in &parts {
        let mut part = zip.by_name(name)?;
        markup(&mut part, reader, how)?;
    }
    // An e-book has its own file for this, whose name only another file tells.
    for name in ["docProps/core.xml", "meta.xml"] {
        if let Ok(part) = zip.by_name(name) {
            let mut text = String::new();
            part.take(1 << 20).read_to_string(&mut text)?;
            let field = |tag: &str| {
                let (_, rest) = text.split_once(&format!("<{tag}>"))?;
                let (value, _) = rest.split_once("</")?;
                Some(unescape(value).into_owned())
            };
            *title = field("dc:title");
            *author = field("meta:initial-creator").or_else(|| field("dc:creator"));
        }
    }
    Ok(())
}

// --- PDF ------------------------------------------------------------------------

/// Takes the text as it is made.
struct ToReader<'a>(&'a mut Reader, Letters, u64);

impl Write for ToReader<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.2 += data.len() as u64;
        if self.2 > LARGEST {
            return Err(io::Error::other("it has more text than a document can"));
        }
        self.1.text(data, &mut |text| self.0.text(text));
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn pdf(
    all: &[u8],
    reader: &mut Reader,
    title: &mut Option<String>,
    author: &mut Option<String>,
) -> Result<()> {
    use pdf_extract::{output_doc, Document as Pdf, PlainTextOutput};
    let mut doc = Pdf::load_mem(all).map_err(|e| anyhow::anyhow!("the PDF is damaged: {e}"))?;
    if doc.is_encrypted() && doc.decrypt("").is_err() {
        bail!("the PDF needs a password");
    }
    if let Ok(info) = doc.trailer.get(b"Info").and_then(|i| i.as_reference()) {
        if let Ok(info) = doc.get_dictionary(info) {
            let field = |name: &[u8]| {
                let text = info.get(name).ok()?.as_str().ok()?;
                Some(pdf_text(text))
            };
            *title = field(b"Title");
            *author = field(b"Author");
        }
    }
    let mut to = ToReader(reader, Letters::default(), 0);
    let to: &mut dyn Write = &mut to;
    output_doc(&doc, &mut PlainTextOutput::new(to))
        .map_err(|e| anyhow::anyhow!("its text could not be read: {e}"))
}

/// Texts outside the pages: UTF-16 when they say so, else much like Latin 1.
fn pdf_text(text: &[u8]) -> String {
    match text {
        [0xFE, 0xFF, wide @ ..] => {
            let units = wide
                .chunks_exact(2)
                .map(|b| u16::from_be_bytes([b[0], b[1]]));
            char::decode_utf16(units)
                .map(|c| c.unwrap_or(' '))
                .collect()
        }
        [0xEF, 0xBB, 0xBF, text @ ..] => String::from_utf8_lossy(text).into_owned(),
        _ => text.iter().map(|b| *b as char).collect(),
    }
}

// --- RTF ------------------------------------------------------------------------

fn rtf(src: &mut dyn ReadSeek, reader: &mut Reader) -> Result<()> {
    /// Groups that hold something other than the text.
    const NOT_TEXT: &[&str] = &[
        "fonttbl",
        "colortbl",
        "stylesheet",
        "info",
        "pict",
        "object",
        "themedata",
        "datastore",
        "listtable",
        "listoverridetable",
        "rsidtbl",
        "generator",
        "latentstyles",
        "xmlnstbl",
        "fldinst",
        "header",
        "footer",
        "headerl",
        "headerr",
        "footerl",
        "footerr",
        "colorschememapping",
    ];
    enum At {
        Text,
        Slash,
        Word(String),
        Hex(u8),
    }
    let mut state = At::Text;
    // Whether each open group is left out.
    let mut groups = vec![false];
    let mut skip_letters = 0;
    pieces(&mut &mut *src, &mut |data| {
        for &b in data {
            let mut again = true;
            while again {
                again = false;
                let out = *groups.last().unwrap_or(&false);
                let mut say = |c: char| {
                    if out {
                    } else if skip_letters > 0 {
                        skip_letters -= 1;
                    } else {
                        reader.text(c.encode_utf8(&mut [0; 4]));
                    }
                };
                state = match std::mem::replace(&mut state, At::Text) {
                    At::Text => match b {
                        b'\\' => At::Slash,
                        b'{' => {
                            if groups.len() < 1000 {
                                groups.push(out);
                            }
                            At::Text
                        }
                        b'}' => {
                            if groups.len() > 1 {
                                groups.pop();
                            }
                            At::Text
                        }
                        b'\r' | b'\n' => At::Text,
                        _ => {
                            say(cp1252(b));
                            At::Text
                        }
                    },
                    At::Slash => match b {
                        b'\'' => At::Hex(0),
                        b'*' => {
                            // Not known to every reader: nothing that is part of the text.
                            if let Some(group) = groups.last_mut() {
                                *group = true;
                            }
                            At::Text
                        }
                        b'\\' | b'{' | b'}' => {
                            say(b as char);
                            At::Text
                        }
                        b'~' => {
                            say(' ');
                            At::Text
                        }
                        _ if b.is_ascii_alphabetic() => At::Word((b as char).into()),
                        _ => At::Text,
                    },
                    At::Hex(high) => {
                        let digit = (b as char).to_digit(16).unwrap_or(0) as u8;
                        // The first digit is kept with a bit that says it is there.
                        if high == 0 {
                            At::Hex(0x10 | digit)
                        } else {
                            say(cp1252((high & 15) << 4 | digit));
                            At::Text
                        }
                    }
                    At::Word(mut word) => {
                        if b.is_ascii_alphanumeric() || (b == b'-' && word.len() < 30) {
                            word.push(b as char);
                            At::Word(word)
                        } else {
                            let at = word.find(|c: char| c == '-' || c.is_ascii_digit());
                            let (name, number) = word.split_at(at.unwrap_or(word.len()));
                            match name {
                                "par" | "line" | "tab" | "cell" | "row" | "page" | "sect" => {
                                    say(' ');
                                }
                                "u" => {
                                    let unit = number.parse::<i32>().unwrap_or(0) as u16;
                                    say(char::from_u32(unit as u32).unwrap_or(' '));
                                    // What an old reader would show instead.
                                    skip_letters = 1;
                                }
                                _ if NOT_TEXT.contains(&name) => {
                                    if let Some(group) = groups.last_mut() {
                                        *group = true;
                                    }
                                }
                                _ => {}
                            }
                            // The space that ends the word is part of it.
                            again = b != b' ';
                            At::Text
                        }
                    }
                };
            }
        }
        Ok(())
    })?;
    reader.end_word();
    Ok(())
}

/// Windows' Latin letters, of which 80 to 9F are its own.
fn cp1252(b: u8) -> char {
    const OWN: &str = "€?‚ƒ„…†‡ˆ‰Š‹Œ?Ž??‘’“”•–—˜™š›œ?žŸ";
    match b {
        0x80..=0x9F => OWN.chars().nth(b as usize - 0x80).unwrap_or('?'),
        _ => b as char,
    }
}

// --- old Office files --------------------------------------------------------------

fn old(src: &mut dyn ReadSeek, reader: &mut Reader) -> Result<()> {
    let mut file = cfb::CompoundFile::open(src).context("its container is damaged")?;
    let mut stream = |name: &str| -> Result<Option<Vec<u8>>> {
        if !file.is_stream(name) {
            return Ok(None);
        }
        let stream = file.open_stream(name)?;
        ensure!(stream.len() <= LARGEST, "it is too large to be read");
        let mut out = Vec::new();
        stream.take(LARGEST).read_to_end(&mut out)?;
        Ok(Some(out))
    };
    if let Some(main) = stream("/WordDocument")? {
        let flags = main.get(10..12).context("the document is cut short")?;
        let flags = u16::from_le_bytes([flags[0], flags[1]]);
        ensure!(flags & 0x100 == 0, "the document needs a password");
        let tables = if flags & 0x200 != 0 {
            "/1Table"
        } else {
            "/0Table"
        };
        let tables = stream(tables)?.context("a document from before Word 97 is not read yet")?;
        return word(&main, &tables, reader).context("the document is damaged");
    }
    if let Some(slides) = stream("/PowerPoint Document")? {
        powerpoint(&slides, reader);
        return Ok(());
    }
    for name in ["/Workbook", "/Book"] {
        if let Some(book) = stream(name)? {
            excel(&book, reader);
            return Ok(());
        }
    }
    bail!("it has no text where such a document has it")
}

fn le16(b: &[u8], at: usize) -> Option<usize> {
    let b = b.get(at..at + 2)?;
    Some(u16::from_le_bytes([b[0], b[1]]) as usize)
}

fn le32(b: &[u8], at: usize) -> Option<usize> {
    let b = b.get(at..at + 4)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
}

/// Letters of one or two bytes.
fn letters(b: &[u8], wide: bool) -> String {
    if !wide {
        return b.iter().map(|b| cp1252(*b)).collect();
    }
    let units = b.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    char::decode_utf16(units)
        .map(|c| c.unwrap_or(' '))
        .collect()
}

/// Word keeps its text in pieces, in the order they were typed; a table says how they follow.
fn word(main: &[u8], tables: &[u8], reader: &mut Reader) -> Option<()> {
    let length = le32(main, 0x4C)?;
    let table = tables.get(le32(main, 0x1A2)?..)?;
    let mut table = table.get(..le32(main, 0x1A6)?)?;
    while table.first() == Some(&1) {
        table = table.get(3 + le16(table, 1)?..)?;
    }
    let table = table.get(5..5 + le32(table, 1)?)?;
    let count = table.len().checked_sub(4)? / 12;
    // Inside a field everything up to its result is code.
    let mut code = 0;
    for i in 0..count {
        let (from, to) = (le32(table, i * 4)?, le32(table, i * 4 + 4)?.min(length));
        if from >= to {
            break;
        }
        let place = le32(table, (count + 1) * 4 + i * 8 + 2)?;
        let wide = place & 0x4000_0000 == 0;
        let at = if wide {
            place
        } else {
            (place & 0x3FFF_FFFF) / 2
        };
        let bytes = (to - from) * if wide { 2 } else { 1 };
        let mut text = String::new();
        for c in letters(main.get(at..at + bytes)?, wide).chars() {
            match c {
                '\u{13}' => code += 1,
                '\u{14}' | '\u{15}' => code = 0,
                _ if code > 0 => {}
                _ => text.push(c),
            }
        }
        reader.text(&text);
    }
    Some(())
}

/// Records inside records; two kinds of them hold text.
fn powerpoint(mut b: &[u8], reader: &mut Reader) {
    while let (Some(version), Some(kind), Some(len)) = (le16(b, 0), le16(b, 2), le32(b, 4)) {
        let body = &b[8.min(b.len())..];
        // The master of all slides, and that of handouts, say only "Click to edit".
        let master = matches!(kind, 0x03F8 | 0x0FC9);
        if version & 15 == 15 && !master {
            // Only what is inside it.
            b = body;
            continue;
        }
        let body = &body[..len.min(body.len())];
        if matches!(kind, 0x0FA0 | 0x0FA8) {
            // A star stands for a date or number that is filled in when it is shown.
            let text = letters(body, kind == 0x0FA0);
            reader.text(if text.trim() == "*" { "" } else { &text });
            reader.end_word();
        }
        b = b.get(8 + len..).unwrap_or_default();
    }
}

/// The table of all texts, each once. It may go on in further records, where a text that is cut
/// begins again with the byte that says how wide its letters are.
fn excel(mut b: &[u8], reader: &mut Reader) {
    let mut parts: Vec<&[u8]> = Vec::new();
    while let (Some(kind), Some(len)) = (le16(b, 0), le16(b, 2)) {
        let body = b.get(4..4 + len).unwrap_or_default();
        match kind {
            0x00FC => parts.push(body),
            0x003C if !parts.is_empty() => parts.push(body),
            _ if !parts.is_empty() => break,
            _ => {}
        }
        b = b.get(4 + len..).unwrap_or_default();
    }
    let _ = shared_texts(&parts, reader);
}

fn shared_texts(parts: &[&[u8]], reader: &mut Reader) -> Option<()> {
    let mut parts = parts.iter().copied();
    let mut part = parts.next()?.get(8..)?;
    let mut skip = 0;
    loop {
        // What follows a text's letters: how it looks, and how it is spoken.
        while skip > 0 || part.is_empty() {
            let here = skip.min(part.len());
            (part, skip) = (&part[here..], skip - here);
            if part.is_empty() {
                part = parts.next()?;
            }
        }
        let mut left = le16(part, 0)?;
        let mut flags = *part.get(2)?;
        part = part.get(3..)?;
        if flags & 8 != 0 {
            skip += le16(part, 0)? * 4;
            part = part.get(2..)?;
        }
        if flags & 4 != 0 {
            skip += le32(part, 0)?;
            part = part.get(4..)?;
        }
        while left > 0 {
            let width = 1 + (flags & 1) as usize;
            let here = left.min(part.len() / width);
            reader.text(&letters(&part[..here * width], width == 2));
            left -= here;
            part = &part[here * width..];
            if left > 0 {
                part = parts.next()?;
                flags = *part.first()?;
                part = &part[1..];
            }
        }
        reader.end_word();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nasdedup_core::documents::Facts;

    fn facts(read: impl FnOnce(&mut Reader)) -> Facts {
        let mut reader = Reader::default();
        read(&mut reader);
        serde_json::from_str(&reader.finish("x", None, None).facts).unwrap()
    }

    fn marked(text: &str, how: &Markup) -> Facts {
        facts(|r| markup(&mut text.as_bytes(), r, how).unwrap())
    }

    #[test]
    fn the_same_words_are_the_same_text_in_every_format() {
        let want = facts(|r| r.text("Caf\u{e9} number 7, and more"));
        assert_eq!(want.words, 5);
        let html = "<html><head><title>No</title></head><!-- <b>no</b> --><p>Caf&#233; \
                    <b>num</b>ber<br>7,<script>if (a<b) no()</script> and&nbsp;more";
        let word = "<w:p><w:r><w:t>Caf\u{e9} nu</w:t></w:r><w:proofErr/><w:r><w:t>mber</w:t>\
                    </w:r></w:p><w:p><w:instrText>no</w:instrText><w:t>7, and</w:t><w:tab/>\
                    <w:t>more</w:t></w:p>";
        let rtf_text =
            b"{\\rtf1\\ansi{\\fonttbl{\\f0 No;}}{\\*\\no no}Caf\\'e9 {\\b num}ber\\par 7, \
                         and\\u160 ?more\\par}";
        let latin = b"Caf\xE9 number\r\n7 and more";
        let read_rtf = facts(|r| rtf(&mut io::Cursor::new(rtf_text), r).unwrap());
        let read_latin = facts(|r| plain(&mut io::Cursor::new(latin), r).unwrap());
        for (name, found) in [
            ("html", marked(html, &HTML)),
            ("word", marked(word, &WORD)),
            ("rtf", read_rtf),
            ("latin", read_latin),
        ] {
            assert_eq!(
                (name, found.text),
                (name, want.text.clone()),
                "{}",
                found.start
            );
        }
    }

    #[test]
    fn letters_may_be_cut_between_two_pieces() {
        let text = "h\u{e9}llo \u{20ac}";
        for cut in 0..text.len() {
            let mut letters = Letters::default();
            let mut out = String::new();
            let (a, b) = text.as_bytes().split_at(cut);
            letters.text(a, &mut |t| out.push_str(t));
            letters.text(b, &mut |t| out.push_str(t));
            assert_eq!(out, text);
        }
    }

    #[test]
    fn an_excel_text_goes_on_in_the_next_record() {
        // One narrow, then one that is cut and turns wide.
        let mut first = vec![0; 8];
        first.extend([2, 0, 0, b'o', b'k', 6, 0, 0, b'a', b'b', b'c']);
        let second = [1, b'd', 0, b'e', 0, b'f', 0];
        let found = facts(|r| {
            shared_texts(&[&first, &second], r);
        });
        assert_eq!((found.words, found.start.as_str()), (2, "okabcdef"));
    }
}
