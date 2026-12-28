//! `nasdedup show {scans|errors|volumes|space|usage|flags|duplicates|reference|extracted|siblings|computers|whereabouts|contents|rules|version}` - read-only views of the agent's database.

use std::path::PathBuf;

use anyhow::Result;
use clap::Subcommand;
use nasdedup_controller::show::{ShowAction, ShowController, ShowEffect, VersionInfo};
use nasdedup_controller::{
    local_time_at, Amount, ContainerRow, Contents, DamagedFile, DocumentReport, DuplicateQuery,
    DuplicateReport, ErrorRow, ExtractedRow, Finding, FlagRow, FolderRow, Found, Group, ItemKind,
    JunkReport, Kin, OnlyReport, Overview, PhotoKin, PhotoReport, ReferenceQuery, ReferenceReport,
    Related, RelatedPhoto, RelatedVideo, Relation, Role, ScanRow, SenderRow, SiblingReport, Side,
    SongReport, SortedRow, SpaceReport, Standing, Tally, UsageRow, VideoKin, VideoReport,
    VolumeStatus,
};

use crate::cli::drive::{self, Waker};
use crate::cli::exit;
use crate::cli::logging::GlobalFlags;
use crate::cli::output::{emit_envelope, format_size, OutputFormat};

#[derive(Debug, Subcommand)]
pub enum ShowCommand {
    /// List the scans in the database, newest first.
    Scans {
        /// Show at most this many.
        #[arg(long, value_name = "N", default_value_t = 20)]
        limit: u32,
    },
    /// List every path one scan could not read, and its verify mismatches.
    Errors {
        /// The scan ID, as printed by `scan` and `show scans`.
        scan: i64,
    },
    /// List every volume the database knows, whether it is permanent or
    /// removable, and whether it is connected now.
    Volumes,
    /// Show where each volume's space went: what the system says is used, what
    /// the scan saw, and what is known about the difference.
    Space {
        /// One scan's figures instead of each volume's latest whole-volume scan.
        #[arg(long, value_name = "SCAN")]
        scan: Option<i64>,
    },
    /// Show how much each account owns and each home folder holds. Hard links
    /// are counted once.
    Usage,
    /// List the rolled-up folders that may be worth scanning in full: large,
    /// among the largest, or grown since the last scan.
    Flags,
    /// List the files and whole folders that are there more than once, those
    /// that would free most first. One copy is kept on every volume in these
    /// figures; copies on other volumes, which may be backups, are counted
    /// apart. Copies are certain when both were read in full, and likely when
    /// `nasdedup compare` found their size and samples the same. Files the rules exclude are not in the index, so look
    /// into a folder before removing it.
    Duplicates {
        /// Show at most this many. The totals are always of all.
        #[arg(long, value_name = "N", default_value_t = 50)]
        limit: usize,
        /// Only copies in the reference set, such as those on a NAS. See
        /// `mark --as reference`.
        #[arg(long)]
        reference: bool,
    },
    /// Show what the reference set has already, for every volume outside it:
    /// which files and whole folders are there, and how much is not. Mark the
    /// reference set with `mark --as reference`.
    Reference {
        /// List what the reference set does not have, instead of what it has.
        #[arg(long)]
        missing: bool,
        /// Show at most this many. The figures are always of all.
        #[arg(long, value_name = "N", default_value_t = 50)]
        limit: usize,
    },
    /// List the archives whose files all lie on disk as well, unpacked.
    Extracted,
    /// List the archives, disk images and folders that hold mostly the same
    /// files as another one, and what differs. An archive is also compared with
    /// the folder it was unpacked to. These are not copies and are in no other
    /// figure. Compared are folders, ZIP, 7z and RAR, discs (ISO, BIN, CHD) and
    /// disk images. Worked out after each scan.
    Siblings {
        /// Show at most this many, up to 1000.
        #[arg(long, value_name = "N", default_value_t = 50)]
        limit: usize,
    },
    /// List the songs that are there in several files, whatever their format,
    /// quality or tags: files with the same sound, and those that sound the
    /// same. With --folders, say for each music folder how many of its songs are
    /// elsewhere too, as good or not. Only music that was read in full counts.
    Songs {
        /// Compare each music folder with everything outside it.
        #[arg(long)]
        folders: bool,
        /// List shorter cuts, remixes and doubtful pairs instead, which are not
        /// counted as the same song.
        #[arg(long, conflicts_with = "folders")]
        versions: bool,
        /// Go through all songs in this folder: is each one elsewhere, and as good?
        /// May be given more than once.
        #[arg(long, value_name = "DIR", conflicts_with_all = ["folders", "versions"])]
        sort_out: Vec<PathBuf>,
        /// With --sort-out: look only in this folder. May be given more than once.
        #[arg(long, value_name = "DIR", requires = "sort_out")]
        against: Vec<PathBuf>,
        /// Show at most this many.
        #[arg(long, value_name = "N", default_value_t = 50)]
        limit: usize,
    },
    /// List the films and episodes that are there in several files, by what they
    /// show and not by their names, with the languages of each. Read are MP4, MOV,
    /// MKV, WebM and MPEG files, and the films on DVD and Blu-ray images. Only what
    /// was read in full counts.
    Videos {
        /// Compare each folder with videos with everything outside it.
        #[arg(long)]
        folders: bool,
        /// List longer, shorter and doubtful ones instead, which are not counted as
        /// the same.
        #[arg(long, conflicts_with = "folders")]
        versions: bool,
        /// Go through all videos in this folder: is each one elsewhere, and as good?
        /// May be given more than once.
        #[arg(long, value_name = "DIR", conflicts_with_all = ["folders", "versions"])]
        sort_out: Vec<PathBuf>,
        /// With --sort-out: look only in this folder. May be given more than once.
        #[arg(long, value_name = "DIR", requires = "sort_out")]
        against: Vec<PathBuf>,
        /// Show at most this many.
        #[arg(long, value_name = "N", default_value_t = 50)]
        limit: usize,
    },
    /// List the pictures that are there in several files: smaller, saved again, in
    /// another format or sent by a messenger. Read are JPEG, HEIC, PNG and WebP. Only
    /// pictures that were read in full count.
    Photos {
        /// Compare each folder with pictures with everything outside it.
        #[arg(long)]
        folders: bool,
        /// List edited, doubtful and next shots instead, which are not counted as the
        /// same.
        #[arg(long, conflicts_with = "folders")]
        versions: bool,
        /// Go through all pictures in this folder: is each one elsewhere, and as good?
        /// May be given more than once.
        #[arg(long, value_name = "DIR", conflicts_with_all = ["folders", "versions"])]
        sort_out: Vec<PathBuf>,
        /// With --sort-out: look only in this folder. May be given more than once.
        #[arg(long, value_name = "DIR", requires = "sort_out")]
        against: Vec<PathBuf>,
        /// Show at most this many.
        #[arg(long, value_name = "N", default_value_t = 50)]
        limit: usize,
    },
    /// List documents with much the same text, whatever their format, the newest
    /// of each group first. They are not copies and are in no other figure.
    Documents {
        /// Show at most this many groups.
        #[arg(long, value_name = "N", default_value_t = 50)]
        limit: usize,
    },
    /// List what may be tidied up, by name: build output, caches, temporary
    /// files, large logs, old installers and the like. Nothing is removed.
    Junk {
        /// Show at most this many.
        #[arg(long, value_name = "N", default_value_t = 50)]
        limit: usize,
    },
    /// Find every copy of something by words of its name or folder, whatever the
    /// other copies are called. A SHA-256 finds that content.
    Search {
        /// Words that all have to be there, in any order and case.
        #[arg(required = true)]
        words: Vec<String>,
        /// Look inside archives and disk images too.
        #[arg(long)]
        inside: bool,
        /// Show at most this many files.
        #[arg(long, value_name = "N", default_value_t = 50)]
        limit: usize,
    },
    /// List the files that were damaged on the disk, as `recheck` and the hub's nightly
    /// rounds found them, and where a good copy is.
    Damaged,
    /// Sum up by folder which files are on one disk only, and so not backed up.
    /// Folders of junk are left out.
    Only {
        /// Show at most this many folders.
        #[arg(long, value_name = "N", default_value_t = 50)]
        limit: usize,
    },
    /// On a hub: list the computers that send their index here, and when they last did.
    Computers,
    /// Sum up where else the files of each computer are: on the hub, twice on one drive, on another
    /// computer, or nowhere. With --format json also the largest folders of each group.
    Whereabouts,
    /// List what is inside an archive, inner archives included. Without FILE,
    /// list every archive that has been opened, those listed only in part first.
    Contents {
        /// The archive, where it is now. It must have been scanned at level 3.
        file: Option<PathBuf>,
    },
    /// Print the built-in rules as TOML, to save and edit for `scan --rules`.
    Rules,
    /// Print the version, the database schema version and the handlers built in.
    Version,
}

pub fn run(globals: &GlobalFlags, cmd: ShowCommand) -> Result<i32> {
    let versions = matches!(
        &cmd,
        ShowCommand::Songs { versions: true, .. }
            | ShowCommand::Videos { versions: true, .. }
            | ShowCommand::Photos { versions: true, .. }
    );
    let of_videos = matches!(&cmd, ShowCommand::Videos { .. });
    let of_photos = matches!(&cmd, ShowCommand::Photos { .. });
    let (folders, limit) = match &cmd {
        ShowCommand::Songs { folders, limit, .. } => (*folders, *limit),
        ShowCommand::Videos { folders, limit, .. } => (*folders, *limit),
        ShowCommand::Photos { folders, limit, .. } => (*folders, *limit),
        ShowCommand::Documents { limit }
        | ShowCommand::Junk { limit }
        | ShowCommand::Only { limit } => (false, *limit),
        _ => (false, 0),
    };
    let action = match cmd {
        ShowCommand::Scans { limit } => ShowAction::Scans { limit },
        ShowCommand::Errors { scan } => ShowAction::Errors { scan },
        ShowCommand::Volumes => ShowAction::Volumes,
        ShowCommand::Space { scan } => ShowAction::Space { scan },
        ShowCommand::Usage => ShowAction::Usage,
        ShowCommand::Flags => ShowAction::Flags,
        ShowCommand::Duplicates { limit, reference } => ShowAction::Duplicates(DuplicateQuery {
            limit,
            reference_only: reference,
        }),
        ShowCommand::Reference { missing, limit } => {
            ShowAction::Reference(ReferenceQuery { limit, missing })
        }
        ShowCommand::Extracted => ShowAction::Extracted,
        ShowCommand::Siblings { limit } => ShowAction::Siblings { limit },
        ShowCommand::Songs {
            sort_out, against, ..
        } if !sort_out.is_empty() => ShowAction::SortOutPaths {
            messy: sort_out,
            tidy: against,
        },
        ShowCommand::Songs { .. } => ShowAction::Songs,
        ShowCommand::Videos {
            sort_out, against, ..
        } if !sort_out.is_empty() => ShowAction::SortOutPaths {
            messy: sort_out,
            tidy: against,
        },
        ShowCommand::Videos { .. } => ShowAction::Videos,
        ShowCommand::Photos {
            sort_out, against, ..
        } if !sort_out.is_empty() => ShowAction::SortOutPaths {
            messy: sort_out,
            tidy: against,
        },
        ShowCommand::Photos { .. } => ShowAction::Photos,
        ShowCommand::Documents { .. } => ShowAction::Documents,
        ShowCommand::Junk { .. } => ShowAction::Junk,
        ShowCommand::Search {
            words,
            inside,
            limit,
        } => ShowAction::Search {
            text: words.join(" "),
            inside,
            limit,
        },
        ShowCommand::Damaged => ShowAction::Damaged,
        ShowCommand::Only { .. } => ShowAction::Only,
        ShowCommand::Computers => ShowAction::Computers,
        ShowCommand::Whereabouts => ShowAction::Whereabouts,
        ShowCommand::Contents { file: None } => ShowAction::Containers,
        ShowCommand::Contents { file: Some(file) } => ShowAction::Contents { file },
        ShowCommand::Rules => ShowAction::Rules,
        ShowCommand::Version => ShowAction::Version,
    };
    let waker = Waker::new();
    let mut controller = ShowController::new(waker.clone(), globals.db_path(), env!("APP_VERSION"));
    let effect = drive::run(&mut controller, &waker, action);
    let json = globals.format == OutputFormat::Json;
    match effect {
        ShowEffect::Scans(rows) if json => emit_envelope(&rows, exit::SUCCESS)?,
        ShowEffect::Scans(rows) => print_scans(&rows),
        ShowEffect::Errors { rows, .. } if json => emit_envelope(&rows, exit::SUCCESS)?,
        ShowEffect::Errors { scan, rows } => print_errors(scan, &rows),
        ShowEffect::Volumes(rows) if json => emit_envelope(&rows, exit::SUCCESS)?,
        ShowEffect::Volumes(rows) => print_volumes(&rows),
        ShowEffect::Space(rows) if json => emit_envelope(&rows, exit::SUCCESS)?,
        ShowEffect::Space(rows) => print_space(&rows),
        ShowEffect::Usage(rows) if json => emit_envelope(&rows, exit::SUCCESS)?,
        ShowEffect::Usage(rows) => print_usage(&rows),
        ShowEffect::Flags(rows) if json => emit_envelope(&rows, exit::SUCCESS)?,
        ShowEffect::Flags(rows) => print_flags(&rows),
        // Only a page asks for them together.
        ShowEffect::Figures(_) => {}
        ShowEffect::Duplicates(r) if json => emit_envelope(&r, exit::SUCCESS)?,
        ShowEffect::Duplicates(r) => print_duplicates(&r),
        ShowEffect::Reference(r) if json => emit_envelope(&r, exit::SUCCESS)?,
        ShowEffect::Reference(r) => print_reference(&r),
        ShowEffect::Extracted(rows) if json => emit_envelope(&rows, exit::SUCCESS)?,
        ShowEffect::Extracted(rows) => print_extracted(&rows),
        ShowEffect::Songs(mut r) => {
            r.rows.truncate(limit);
            r.folders.truncate(limit);
            r.related.truncate(limit);
            match json {
                true => emit_envelope(&r, exit::SUCCESS)?,
                false if folders => print_folders(&r.folders),
                false if versions => print_song_versions(&r),
                false => print_songs(&r),
            }
        }
        ShowEffect::Videos(mut r) => {
            r.rows.truncate(limit);
            r.folders.truncate(limit);
            r.related.truncate(limit);
            match json {
                true => emit_envelope(&r, exit::SUCCESS)?,
                false if folders => print_folders(&r.folders),
                false if versions => print_video_versions(&r),
                false => print_videos(&r),
            }
        }
        ShowEffect::Photos(mut r) => {
            r.rows.truncate(limit);
            r.folders.truncate(limit);
            r.related.truncate(limit);
            match json {
                true => emit_envelope(&r, exit::SUCCESS)?,
                false if folders => print_folders(&r.folders),
                false if versions => print_photo_versions(&r),
                false => print_photos(&r),
            }
        }
        ShowEffect::SortedOut(r) if json && of_photos => {
            let rows: Vec<_> = r.photos.iter().take(limit).collect();
            emit_envelope(&rows, exit::SUCCESS)?;
        }
        ShowEffect::SortedOut(r) if of_photos => print_sorted(&r.photos, limit),
        ShowEffect::SortedOut(r) if json && of_videos => {
            emit_envelope(
                &r.videos.iter().take(limit).collect::<Vec<_>>(),
                exit::SUCCESS,
            )?;
        }
        ShowEffect::SortedOut(r) if json => {
            emit_envelope(
                &r.songs.iter().take(limit).collect::<Vec<_>>(),
                exit::SUCCESS,
            )?;
        }
        ShowEffect::SortedOut(r) if of_videos => print_sorted(&r.videos, limit),
        ShowEffect::SortedOut(r) => print_sorted(&r.songs, limit),
        ShowEffect::Answered => {}
        ShowEffect::Documents(mut r) => {
            r.rows.truncate(limit);
            match json {
                true => emit_envelope(&r, exit::SUCCESS)?,
                false => print_documents(&r),
            }
        }
        ShowEffect::Junk(mut r) => {
            r.rows.truncate(limit);
            match json {
                true => emit_envelope(&r, exit::SUCCESS)?,
                false => print_junk(&r),
            }
        }
        ShowEffect::Only(mut r) => {
            r.folders.truncate(limit);
            match json {
                true => emit_envelope(&r, exit::SUCCESS)?,
                false => print_only(&r),
            }
        }
        ShowEffect::Damaged(all) if json => emit_envelope(&all, exit::SUCCESS)?,
        ShowEffect::Damaged(all) => print_damaged(&all),
        ShowEffect::Found(found) if json => emit_envelope(&found, exit::SUCCESS)?,
        ShowEffect::Found(found) => print_found(&found),
        ShowEffect::Siblings(r) if json => emit_envelope(&r, exit::SUCCESS)?,
        ShowEffect::Siblings(r) => print_siblings(&r),
        ShowEffect::Computers(rows) if json => emit_envelope(&rows, exit::SUCCESS)?,
        ShowEffect::Computers(rows) => print_computers(&rows),
        ShowEffect::Whereabouts(known) if json => emit_envelope(&known, exit::SUCCESS)?,
        ShowEffect::Whereabouts(known) => print_whereabouts(&known),
        ShowEffect::Containers(rows) if json => emit_envelope(&rows, exit::SUCCESS)?,
        ShowEffect::Containers(rows) => print_containers(&rows),
        ShowEffect::Contents(c) if json => emit_envelope(&c, exit::SUCCESS)?,
        ShowEffect::Contents(c) => print_contents(&c),
        ShowEffect::Rules(rules) if json => emit_envelope(&rules, exit::SUCCESS)?,
        ShowEffect::Rules(rules) => print!("{}", rules.toml),
        ShowEffect::Version(version) if json => emit_envelope(&version, exit::SUCCESS)?,
        ShowEffect::Version(version) => print_version(&version),
        ShowEffect::Failed(failure) => return Err(exit::from_failure(failure)),
    }
    Ok(exit::SUCCESS)
}

fn print_damaged(all: &[DamagedFile]) {
    for d in all {
        let what = if d.readable {
            "changed"
        } else {
            "cannot be read"
        };
        println!(
            "{}/{}  {what}, found {}",
            d.volume_id,
            d.path,
            local_time_at(d.found_at)
        );
        for c in &d.good {
            println!("  good copy: {}/{}", c.volume_id, c.path);
        }
        if d.good.is_empty() {
            println!("  no good copy is known; look in a snapshot or backup");
        }
    }
    if all.is_empty() {
        println!("no damaged file was found among those that were read again");
    }
}

fn print_only(r: &OnlyReport) {
    println!(
        "{:>11} {:>9}  {:>12}  FOLDER",
        "ONLY HERE", "FILES", "NOT COMPARED"
    );
    for f in &r.folders {
        println!(
            "{:>11} {:>9}  {:>12}  {}/{}",
            format_size(f.certain.bytes),
            f.certain.files,
            format_size(f.maybe.bytes),
            f.volume_id,
            f.path
        );
    }
    println!(
        "{} files, {} are on one disk only; {} files were not compared yet",
        r.certain.files,
        format_size(r.certain.bytes),
        r.maybe.files
    );
}

fn print_found(found: &Found) {
    for h in &found.hits {
        println!("{}  {}  {} copies", h.name, format_size(h.bytes), h.count);
        for c in &h.copies {
            println!("  {}/{}", c.volume_id, c.path);
        }
        for (c, path) in &h.inside {
            println!("  {}/{} -> {path}", c.volume_id, c.path);
        }
    }
    if found.hits.is_empty() {
        println!("Nothing by that name is in the index");
    } else if found.more {
        println!("There are more; use more words, or --limit");
    }
}

fn print_whereabouts(known: &Overview) {
    for c in &known.computers {
        println!("{}", c.hostname);
        for group in Group::ALL {
            let what = match group {
                Group::OnHub => "also on the hub",
                Group::Twice => "again on the same drive",
                Group::OtherDrive => "again on another drive",
                Group::Elsewhere => "also on another computer",
                Group::Only => "nowhere else",
            };
            print_tally(what, &c.part(group).tally);
        }
        print_tally("not compared", &c.not_known);
    }
    if known.between.files > 0 {
        println!("On two computers, not on the hub");
        print_tally("each once", &known.between);
    }
}

fn print_tally(what: &str, t: &Tally) {
    let alike = match t.alike_bytes {
        0 => String::new(),
        n => format!(", {} of it only alike", format_size(n)),
    };
    println!(
        "  {what:<26} {} files, {}{alike}",
        t.files,
        format_size(t.bytes)
    );
}

fn print_version(v: &VersionInfo) {
    println!("nasdedup {}", v.version);
    println!("  database schema  {}", v.schema_version);
    println!("  handlers         {}", v.handlers.join(", "));
}

fn print_scans(rows: &[ScanRow]) {
    println!(
        "{:>6}  {:<12} {:>6}  {:<24} ROOT",
        "SCAN", "STATUS", "ERRORS", "VOLUME"
    );
    for s in rows {
        let root = if s.root_path.is_empty() {
            "(volume root)"
        } else {
            &s.root_path
        };
        println!(
            "{:>6}  {:<12} {:>6}  {:<24} {}",
            s.scan_id, s.status, s.error_count, s.volume_id, root
        );
    }
}

fn print_volumes(rows: &[VolumeStatus]) {
    println!(
        "{:<24} {:<9}  {:<13}  {:<16} MOUNTED AT",
        "VOLUME", "KIND", "STATE", "LABEL"
    );
    for v in rows {
        println!(
            "{:<24} {:<9}  {:<13}  {:<16} {}",
            v.volume_id,
            if v.permanent {
                "permanent"
            } else {
                "removable"
            },
            v.state.as_str(),
            v.label.as_deref().unwrap_or("-"),
            v.mount_point.as_deref().unwrap_or("-")
        );
        if v.reference {
            println!("  is the reference set");
        }
        for f in &v.marked_folders {
            let what = if f.is_reference { "in" } else { "not in" };
            println!("  {} is {what} the reference set", f.path);
        }
    }
}

fn print_space(rows: &[SpaceReport]) {
    if rows.is_empty() {
        println!("No whole volume has been scanned yet.");
    }
    let size = |b: Option<u64>| b.map_or("not known".to_string(), format_size);
    for r in rows {
        println!("{} (scan {})", r.volume_id, r.scan_id);
        println!(
            "  capacity {}, used {}, free {}",
            size(r.capacity),
            size(r.used),
            size(r.free)
        );
        println!(
            "  scanned  {} on disk ({} logical)",
            format_size(r.scanned_allocated),
            format_size(r.scanned_bytes)
        );
        for i in &r.items {
            println!(
                "  {:<17} {:<12} {} [{}{}]",
                i.kind,
                size(i.bytes),
                i.detail,
                if i.in_scan {
                    "in the scanned figure; "
                } else {
                    ""
                },
                i.method
            );
        }
        match r.unexplained {
            Some(b) if b < 0 => println!(
                "  unexplained       -{} (files that share blocks count more than once)",
                format_size(b.unsigned_abs())
            ),
            Some(b) => println!("  unexplained       {}", format_size(b as u64)),
            None => {}
        }
    }
}

fn print_usage(rows: &[UsageRow]) {
    println!(
        "{:<8} {:>12} {:>12} {:>9}  {:<32} VOLUME",
        "BY", "ON DISK", "SIZE", "FILES", "NAME"
    );
    for u in rows {
        println!(
            "{:<8} {:>12} {:>12} {:>9}  {:<32} {}",
            u.by,
            format_size(u.allocated),
            format_size(u.bytes),
            u.files,
            u.name,
            u.volume_id
        );
    }
}

fn print_flags(rows: &[FlagRow]) {
    if rows.is_empty() {
        println!("No rolled-up folder is flagged.");
    }
    for f in rows {
        println!(
            "{:>12}  {} ({} files): {}",
            format_size(f.bytes),
            f.path,
            f.files,
            f.reasons.join(", ")
        );
    }
}

/// `3.0 GiB`, or `0 B to 3.0 GiB` when it is not certain.
fn range(low: u64, high: u64) -> String {
    if low == high {
        format_size(high)
    } else {
        format!("{} to {}", format_size(low), format_size(high))
    }
}

fn print_duplicates(r: &DuplicateReport) {
    /// Copies named in the text; JSON has more.
    const NAMED: usize = 10;
    for i in &r.items {
        let what = match i.kind {
            ItemKind::Folder => format!("folder, {} files, {}", i.files, format_size(i.bytes)),
            ItemKind::File => format!("file, {}", format_size(i.bytes)),
        };
        let gain = match (i.high, i.other_volumes) {
            (0, other) => format!("{} on other volumes", format_size(other)),
            (_, 0) => format!("{} extra", range(i.low, i.high)),
            (_, other) => format!(
                "{} extra, {} on other volumes",
                range(i.low, i.high),
                format_size(other)
            ),
        };
        let sure = if i.confirmed { "" } else { ", likely" };
        println!("{gain} ({} copies of a {what}{sure})", i.copies);
        for c in i.paths.iter().take(NAMED) {
            let role = match c.role {
                Role::Kept => "one",
                Role::Extra => "extra",
                Role::OtherVolume => "other",
            };
            let mark = if c.reference { ", reference" } else { "" };
            println!("    {role:<6} {} [{}{mark}]", c.path, c.volume_id);
        }
        if i.copies > NAMED as u64 {
            println!("    and {} more", i.copies - NAMED as u64);
        }
    }
    let groups = r.folder_groups + r.file_groups;
    if groups == 0 {
        println!("No duplicates among the files that were hashed.");
    } else {
        if groups > r.items.len() as u64 {
            println!("({} of {groups} shown; --limit shows more)", r.items.len());
        }
        println!(
            "Total: {} in extra copies, {} more in copies on other volumes",
            range(r.low, r.high),
            format_size(r.other_volumes)
        );
        println!(
            "  {} folders and {} files are there more than once",
            r.folder_groups, r.file_groups
        );
        if r.likely + r.likely_other_volumes > 0 {
            println!(
                "  Likely, not in the total: {} in extra copies, {} on other volumes",
                format_size(r.likely),
                format_size(r.likely_other_volumes)
            );
        }
        println!("  method: {}", r.method);
    }
    for t in &r.intentional {
        println!(
            "Kept on purpose: {} files, {} ({})",
            t.files,
            format_size(t.bytes),
            t.reason
        );
    }
    if r.not_compared_files > 0 {
        println!(
            "Not compared yet: {} files, {}, that have the size of another one (nasdedup compare)",
            r.not_compared_files,
            format_size(r.not_compared_bytes)
        );
    }
    if r.rolled_up_files > 0 {
        println!(
            "Not looked into: {} files, {}, in folders that are only counted as a whole",
            r.rolled_up_files,
            format_size(r.rolled_up_bytes)
        );
    }
}

fn print_reference(r: &ReferenceReport) {
    if r.reference.is_empty() {
        println!("Nothing is marked as the reference set. Mark a volume, a share or a folder:");
        println!("  nasdedup mark --volume ID|DIR --as reference");
        println!("  nasdedup mark --folder DIR --as reference");
        return;
    }
    let name = |volume: &str, path: &str| match path {
        "" => format!("all of {volume}"),
        path => format!("{path} [{volume}]"),
    };
    for i in &r.items {
        let what = match i.kind {
            ItemKind::Folder => format!("folder, {} files", i.files),
            ItemKind::File => "file".to_string(),
        };
        let standing = match i.standing {
            Standing::There => "there",
            Standing::Likely => "likely there",
            Standing::NotKnown => "not known",
            Standing::NotThere => "not there",
        };
        println!(
            "{:>12}  {standing:<12}  {} ({what})",
            format_size(i.bytes),
            name(&i.volume_id, &i.path)
        );
        if let Some(e) = &i.example {
            let of = if i.kind == ItemKind::Folder {
                "its largest file is "
            } else {
                ""
            };
            println!("{:28}{of}{}", "", name(&e.volume_id, &e.path));
        }
    }
    if r.item_count > r.items.len() as u64 {
        println!(
            "({} of {} shown; --limit shows more)",
            r.items.len(),
            r.item_count
        );
    }
    println!("Reference set:");
    for m in &r.reference {
        let not = if m.is_reference { "" } else { "without " };
        println!("  {not}{}", name(&m.volume_id, &m.path));
    }
    let amount = |a: &Amount| format!("{} files, {}", a.files, format_size(a.bytes));
    for v in &r.volumes {
        println!("{}", v.volume_id);
        println!("  there         {}", amount(&v.there));
        if v.there.files > 0 {
            println!("                {} on disk", range(v.low, v.high));
        }
        println!("  likely there  {}", amount(&v.likely));
        println!(
            "  not known     {}{}",
            amount(&v.not_known),
            if v.not_known.files > 0 {
                " (nasdedup compare)"
            } else {
                ""
            }
        );
        println!("  not there     {}", amount(&v.not_there));
        if v.not_there_but_elsewhere.files > 0 {
            println!(
                "                of which {} also elsewhere",
                amount(&v.not_there_but_elsewhere)
            );
        }
    }
}

fn print_extracted(rows: &[ExtractedRow]) {
    if rows.is_empty() {
        println!("No archive has all of its files on disk as well.");
    }
    for e in rows {
        println!("{:>12}  {} [{}]", range(e.low, e.high), e.path, e.volume_id);
        let place = match &e.extracted_to {
            Some(p) if p.path.is_empty() => format!("in the top folder of {}", p.volume_id),
            Some(p) => format!("in {} [{}]", p.path, p.volume_id),
            None => "in more than one place".to_string(),
        };
        println!(
            "{:14}its {} files, {}, are {place}; {}",
            "",
            e.files,
            format_size(e.unpacked_bytes),
            e.method
        );
    }
}

fn print_songs(report: &SongReport) {
    if report.rows.is_empty() {
        println!("No song in several versions among the music that was read in full.");
    }
    for song in &report.rows {
        let by = if song.artist.is_empty() { "" } else { " by " };
        println!("{}{by}{}", song.title, song.artist);
        for v in &song.versions {
            let how = match v.relation {
                Relation::Best => "best",
                Relation::Copy => "same file",
                Relation::SameSound => "same sound, other tags",
                Relation::SameRecording => "sounds the same",
                Relation::SameTitle => "same title and length",
            };
            let (codec, kbps) = (&v.facts.codec, v.facts.kbps);
            println!(
                "  {how:<23} {codec:>6} {kbps:>5} kbps  {} [{}]",
                v.file.path, v.file.volume_id
            );
        }
    }
    println!(
        "{} music files, {} songs in several versions, {} in all but the best",
        report.files,
        report.songs,
        format_size(report.extra_bytes)
    );
}

fn print_folders(folders: &[FolderRow]) {
    println!("  works  as good  worse  only here  folder (elsewhere means outside it)");
    for f in folders {
        println!(
            "{:>7} {:>8} {:>6} {:>10}  {} [{}]",
            f.songs, f.covered, f.worse, f.only_here, f.path, f.volume_id
        );
    }
}

fn print_song_versions(report: &SongReport) {
    for r in &report.related {
        let how = match r.kin {
            Kin::Unsure => "maybe the same",
            Kin::OtherName => "same sound, other name",
            Kin::PartOf => "shorter or longer",
            Kin::OtherMix => "another mix",
        };
        let file = |r: &Related| r.files.first().map_or(String::new(), |f| f.path.clone());
        let ask = if r.open { "? " } else { "  " };
        println!("{ask}{how:<23} {}", file(&r.one));
        println!(
            "  {:>3}% and {:>3}%, fit {:>3}% {}",
            r.of_one,
            r.of_other,
            r.fit,
            file(&r.other)
        );
    }
}

fn print_sorted<F>(all: &[SortedRow<F>], limit: usize) {
    let word = |f: Finding| match f {
        Finding::Better => "better there",
        Finding::AsGood => "as good there",
        Finding::TwiceHere => "twice here",
        Finding::Worse => "only worse there",
        Finding::OtherLanguage => "in another language",
        Finding::Unsure => "maybe there",
        Finding::OtherVersion => "other version there",
        Finding::Nowhere => "not there",
    };
    for r in all.iter().take(limit) {
        println!("{:<20} {}", word(r.finding), r.file.path);
        if let Some((f, _)) = &r.other {
            println!("{:<20} {}", "", f.path);
        }
    }
    for f in [
        Finding::Better,
        Finding::AsGood,
        Finding::TwiceHere,
        Finding::Worse,
        Finding::OtherLanguage,
        Finding::Unsure,
        Finding::OtherVersion,
        Finding::Nowhere,
    ] {
        let of = || all.iter().filter(move |r| r.finding == f);
        let bytes = of().map(|r| r.file.bytes).sum();
        println!(
            "{}: {} files, {}",
            word(f),
            of().count(),
            format_size(bytes)
        );
    }
}

fn print_photos(report: &PhotoReport) {
    for picture in &report.rows {
        println!("{}", picture.title);
        for (n, v) in picture.versions.iter().enumerate() {
            let how = match (n, v.copy, v.extra) {
                (0, _, _) => "best",
                (_, true, _) => "same file",
                (_, _, true) => "extra copy",
                _ => "has its own",
            };
            let f = &v.facts;
            let (size, bytes) = (
                format!("{}x{}", f.width, f.height),
                format_size(v.file.bytes),
            );
            let place = v.file.shown();
            println!("  {how:<11} {size:>10} {:<4} {bytes:>10} {place}", f.format);
            if !v.own.is_empty() {
                println!("  {:<11} {}", "", v.own.join(", "));
            }
        }
    }
    println!(
        "{} pictures, {} in several files, {} in extra copies",
        report.files,
        report.pictures,
        format_size(report.extra_bytes)
    );
}

fn print_photo_versions(report: &PhotoReport) {
    for r in &report.related {
        let how = match r.kin {
            PhotoKin::Unsure => "maybe the same",
            PhotoKin::Edited => "edited",
            PhotoKin::NextShot => "seconds apart",
        };
        let file = |r: &RelatedPhoto| r.files.first().map_or(String::new(), |f| f.shown());
        let ask = if r.open { "? " } else { "  " };
        println!("{ask}{how:<15} {}", file(&r.one));
        println!("  {:>3}% alike      {}", r.alike, file(&r.other));
    }
}

fn print_videos(report: &VideoReport) {
    for film in &report.rows {
        println!("{}", film.title);
        for (n, v) in film.versions.iter().enumerate() {
            let how = match (n, v.copy, v.extra) {
                (0, _, _) => "best",
                _ if v.file.title > 0 => "on a disc",
                (_, true, _) => "same file",
                (_, _, true) => "extra copy",
                _ => "has its own",
            };
            let f = &v.facts;
            let size = format!("{}x{}", f.width, f.height);
            let spoken = f.languages().join(",");
            let place = v.file.shown();
            println!(
                "  {how:<11} {size:>9} {:<6} {:>6} kbps {spoken:<8} {place}",
                f.codec, f.kbps
            );
            if !v.own.is_empty() {
                println!("  {:<11} {}", "", v.own.join(", "));
            }
        }
    }
    println!(
        "{} videos, {} works in several files, {} in extra copies",
        report.files,
        report.films,
        format_size(report.extra_bytes)
    );
}

fn print_video_versions(report: &VideoReport) {
    for r in &report.related {
        let how = match r.kin {
            VideoKin::Unsure => "maybe the same",
            VideoKin::PartOf => "shorter or longer",
            VideoKin::InPart => "partly the same",
        };
        let file = |r: &RelatedVideo| r.files.first().map_or(String::new(), |f| f.shown());
        let ask = if r.open { "? " } else { "  " };
        println!("{ask}{how:<18} {}", file(&r.one));
        println!(
            "  {:>3}% and {:>3}%      {}",
            r.of_one,
            r.of_other,
            file(&r.other)
        );
    }
}

fn print_documents(report: &DocumentReport) {
    if report.rows.is_empty() {
        println!("No documents much alike among those that were read in full.");
    }
    for family in &report.rows {
        for (i, d) in family.drafts.iter().enumerate() {
            let how = match (i, d.same_text) {
                (0, _) => "newest".to_string(),
                (_, true) => "same text".to_string(),
                _ => format!("{}%", d.percent),
            };
            println!("  {how:<10} {} [{}]", d.file.path, d.file.volume_id);
        }
        println!();
    }
    println!(
        "{} documents, {} of them without text; {} in {} groups",
        report.files, report.without_text, report.alike, report.families
    );
}

fn print_junk(report: &JunkReport) {
    for j in &report.rows {
        let place = if j.path.is_empty() {
            "(all over)"
        } else {
            &j.path
        };
        let size = format_size(j.bytes);
        println!(
            "{size:>11}  {:<27} {place} [{}] ({})",
            j.kind.title(),
            j.volume_id,
            j.why
        );
    }
    for (kind, bytes, files) in &report.kinds {
        println!("{}: {}, {files} files", kind.title(), format_size(*bytes));
    }
}

fn print_siblings(report: &SiblingReport) {
    if report.rows.is_empty() {
        println!("No archive, disk image or folder is much like another.");
    }
    let place = |s: &Side| match &s.inside {
        Some(inside) => format!("{inside}, in {} [{}]", s.path, s.volume_id),
        None => format!("{} [{}]", s.path, s.volume_id),
    };
    for r in &report.rows {
        let what = if r.one.folder { "folder  " } else { "" };
        println!("{:>4}%  {what}{}", r.percent, place(&r.one));
        let what = if r.other.folder { "folder  " } else { "" };
        println!("  like  {what}{}", place(&r.other));
        println!(
            "        {} files are the same, {} changed, {} not there, {} added there",
            r.same, r.changed, r.missing, r.added
        );
        for (what, paths, all) in [
            ("changed", &r.changed_paths, r.changed),
            ("not there", &r.missing_paths, r.missing),
            ("added", &r.added_paths, r.added),
        ] {
            if !paths.is_empty() {
                let more = all as usize - paths.len();
                let more = if more > 0 {
                    format!(", and {more} more")
                } else {
                    String::new()
                };
                println!("        {what}: {}{more}", paths.join(", "));
            }
        }
        if r.dated > 0 {
            println!(
                "        {} of {} same files have the same date",
                r.same_date, r.dated
            );
        }
        if r.newer > 0 {
            println!("        {} of the changed files are newer there", r.newer);
        }
        if let Some(at) = r.unpacked_at {
            println!(
                "        most files there were created about {}",
                local_time_at(at)
            );
        }
    }
    let shown = report.rows.len() as u64;
    if report.total > shown {
        println!("{} more are not shown", report.total - shown);
    }
}

fn print_computers(rows: &[SenderRow]) {
    if rows.is_empty() {
        println!("No other computer sends its index here.");
    }
    for c in rows {
        println!(
            "{:<24} {:<8} {} files, {}, last synced {}",
            c.hostname,
            c.os,
            c.files,
            format_size(c.bytes),
            local_time_at(c.last_sync)
        );
    }
}

fn print_containers(rows: &[ContainerRow]) {
    if rows.is_empty() {
        println!("No archive has been opened yet.");
    }
    for c in rows {
        println!(
            "{:>9} members  {:<10}  {} [{}]",
            c.members, c.handler, c.path, c.volume_id
        );
        if let Some(note) = &c.note {
            let part = if c.complete { "Note" } else { "Listed in part" };
            println!("{:19}{part}: {note}", "");
        }
    }
}

fn print_contents(c: &Contents) {
    for m in &c.members {
        let size = match m.kind.as_str() {
            "file" => format_size(m.size),
            other => other.to_string(),
        };
        let note = m.note.as_ref().map(|n| format!("  ({n})"));
        println!("{size:>12}  {}{}", m.path, note.unwrap_or_default());
    }
    if let Some(note) = &c.note {
        println!("Note: {note}");
    }
    if !c.complete {
        println!("Warning: the archive could only be listed in part");
    }
}

fn print_errors(scan: i64, rows: &[ErrorRow]) {
    if rows.is_empty() {
        println!("Scan {scan} read every path it visited.");
    }
    for e in rows {
        println!("{} [{}] {}", e.path, e.kind, e.message);
    }
}
