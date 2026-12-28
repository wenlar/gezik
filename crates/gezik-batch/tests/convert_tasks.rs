//! Converting and running user commands as engine jobs: outputs next to the inputs, in a
//! subfolder or in place of the originals, conflicts, inputs left out, ffmpeg (the fake one),
//! user commands with and without an output (`examples/fake_tool.rs`), and one undo that
//! brings every original back byte for byte.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gezik_batch::convert::ffmpeg::find_ffmpeg;
use gezik_batch::tasks::{CommandTask, ConvertTask, ConvertTools, ConvertWhat, is_ffmpeg_needed};
use gezik_core::batch::convert::{CommandSpec, Eol, ImageFormat, ImageOptions, MediaPreset, Output, TextOptions};
use gezik_ops::{Answer, Decision, Engine, Event, JobId, Report, Settings, Task};

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("gezik-convert-task-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    gezik_platform::trash::purge_at_thread_end(&d);
    d
}

fn engine(d: &Path) -> Engine {
    Engine::new(Settings { pending_deletes: Some(d.join("pending-deletes")), ..Settings::default() }, || {})
}

/// Runs `job` to the end; `decision` settles any conflicts (default: their defaults).
fn finish_with(engine: &Engine, job: JobId, decision: Option<Decision>) -> (Report, Vec<Event>) {
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut seen = Vec::new();
    loop {
        for event in engine.drain() {
            match &event {
                Event::Conflicts { job: j, conflicts } if *j == job => {
                    let decisions = conflicts.iter().map(|c| decision.unwrap_or(c.decision)).collect();
                    engine.decide(job, decisions);
                }
                Event::Question { job: j, id, .. } if *j == job => engine.answer(job, *id, Answer::Cancel),
                Event::Finished { job: j, report } if *j == job => {
                    let report = report.clone();
                    seen.push(event);
                    return (report, seen);
                }
                _ => {}
            }
            seen.push(event);
        }
        assert!(Instant::now() < deadline, "job {job} did not finish");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn run(engine: &Engine, task: impl Task + 'static) -> Report {
    finish_with(engine, engine.submit(Box::new(task)), None).0
}

fn undo(engine: &Engine) -> Report {
    let report = finish_with(engine, engine.undo().expect("something to undo"), None).0;
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    report
}

/// Names in `d` that a temporary file or staging folder would have.
fn leftovers(d: &Path) -> Vec<String> {
    std::fs::read_dir(d)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".gezik-"))
        .collect()
}

/// The names in `d` (Gezik's own and the engine's notes left out), sorted.
fn names(d: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(d)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| !name.starts_with(".gezik-") && name != "pending-deletes" && name != "copying")
        .collect();
    names.sort();
    names
}

/// What the trash holds that was trashed from `original`, as its records say (the Recycle
/// Bin's `$I` files, the freedesktop `.trashinfo` files); `None` where the trash is not looked
/// into (macOS).
fn trashed_from(original: &Path) -> Option<Vec<PathBuf>> {
    #[cfg(windows)]
    {
        let root = original.ancestors().last()?;
        let wanted = original.to_string_lossy().to_lowercase();
        let mut found = Vec::new();
        for user in std::fs::read_dir(root.join("$Recycle.Bin")).ok()?.flatten() {
            let Ok(entries) = std::fs::read_dir(user.path()) else { continue };
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let Some(rest) = name.strip_prefix("$I") else { continue };
                let Ok(bytes) = std::fs::read(entry.path()) else { continue };
                // Version 2: the path's length (in UTF-16 units) at 24, the path at 28;
                // version 1: the path at 24, 260 units.
                let path = match bytes.get(..8).map(|v| v[0]) {
                    Some(2) if bytes.len() >= 28 => &bytes[28..],
                    Some(1) if bytes.len() >= 24 => &bytes[24..],
                    _ => continue,
                };
                let units: Vec<u16> =
                    path.as_chunks::<2>().0.iter().map(|&c| u16::from_le_bytes(c)).take_while(|&u| u != 0).collect();
                if String::from_utf16_lossy(&units).to_lowercase() == wanted {
                    found.push(user.path().join(format!("$R{rest}")));
                }
            }
        }
        Some(found)
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let uid = std::fs::metadata(original.parent()?).ok()?.uid();
        let data_home = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))?;
        let mut trashes = vec![data_home.join("Trash")];
        trashes.extend(original.ancestors().skip(1).map(|dir| dir.join(format!(".Trash-{uid}"))));
        let mut found = Vec::new();
        for trash in trashes {
            let Ok(entries) = std::fs::read_dir(trash.join("info")) else { continue };
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let Some(stem) = name.strip_suffix(".trashinfo") else { continue };
                let text = std::fs::read_to_string(entry.path()).unwrap_or_default();
                let Some(path) = text.lines().find_map(|line| line.strip_prefix("Path=")) else { continue };
                // A volume's `.Trash-<uid>` keeps the path relative to the folder it is in.
                let top = trash.parent().unwrap_or(Path::new("/"));
                if top.join(percent_decoded(path)) == original {
                    found.push(trash.join("files").join(stem));
                }
            }
        }
        Some(found)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = original;
        None
    }
}

#[cfg(target_os = "linux")]
fn percent_decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(byte) = text.get(i + 1..i + 3).and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The trash holds `original` under its own name and folder, with `bytes` (not under a
/// temporary name Gezik gave it).
fn in_the_trash(original: &Path, bytes: &[u8]) {
    let Some(found) = trashed_from(original) else {
        if cfg!(any(windows, target_os = "linux")) {
            panic!("the trash could not be looked into");
        }
        return;
    };
    assert!(
        found.iter().any(|item| std::fs::read(item).is_ok_and(|b| b == bytes)),
        "{} is not in the trash under its own name ({found:?})",
        original.display()
    );
}

/// A small picture at `path`, in the format its extension says.
fn picture(path: &Path) {
    let img = image::RgbImage::from_fn(8, 6, |x, y| image::Rgb([(x * 30) as u8, (y * 40) as u8, 128]));
    img.save(path).unwrap();
}

fn image_options(format: ImageFormat) -> ImageOptions {
    ImageOptions { format, ..ImageOptions::DEFAULT }
}

fn text_options(eol: Eol) -> TextOptions {
    TextOptions { from: None, to: String::new(), bom: false, eol, trim_trailing: false, final_newline: false }
}

fn convert(inputs: Vec<PathBuf>, what: ConvertWhat, output: Output) -> ConvertTask {
    ConvertTask::new(inputs, what, output, ConvertTools::default())
}

/// A program `cargo test` builds with the examples (`target/<profile>/examples/<name>`).
fn example(name: &str) -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let path = exe
        .ancestors()
        .map(|dir| dir.join("examples").join(format!("{name}{}", std::env::consts::EXE_SUFFIX)))
        .find(|p| p.is_file())
        .unwrap_or_default();
    assert!(path.is_file(), "{} is missing: run `cargo test -p gezik-batch` (it builds the examples)", path.display());
    path
}

fn command(run: &[&str], output: Option<&str>) -> CommandSpec {
    let mut list = vec![example("fake_tool").to_string_lossy().into_owned()];
    list.extend(run.iter().map(|s| s.to_string()));
    CommandSpec {
        name: "Fake".into(),
        run: list,
        output: output.map(str::to_owned),
        types: Vec::new(),
        folders: false,
        parallel: 2,
        shortcut: None,
        menu: None,
        ask: false,
    }
}

#[test]
fn a_jpeg_converts_to_png_next_to_it_and_undo_trashes_the_png() {
    let d = dir("jpeg-png");
    let jpg = d.join("photo.jpg");
    picture(&jpg);
    let before = std::fs::read(&jpg).unwrap();
    let engine = engine(&d);
    let task = convert(vec![jpg.clone()], ConvertWhat::Image(image_options(ImageFormat::Png)), Output::SameFolder);
    let report = run(&engine, task);
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    let png = d.join("photo.png");
    assert_eq!(report.results, std::slice::from_ref(&png));
    assert_eq!(image::open(&png).unwrap().into_rgb8().dimensions(), (8, 6));
    assert!(leftovers(&d).is_empty(), "{:?}", leftovers(&d));
    assert_eq!(engine.undo_label().as_deref(), Some("Convert 1 item"));
    undo(&engine);
    assert_eq!(names(&d), ["photo.jpg"]);
    assert_eq!(std::fs::read(&jpg).unwrap(), before);

    // The same extension: a new name beside it.
    let task = convert(vec![jpg.clone()], ConvertWhat::Image(image_options(ImageFormat::Jpeg)), Output::SameFolder);
    let report = run(&engine, task);
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert_eq!(names(&d), ["photo (converted).jpg", "photo.jpg"]);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn replacing_originals_trashes_them_and_undo_brings_back_their_bytes() {
    let d = dir("replace");
    let (png, jpg) = (d.join("a.png"), d.join("b.jpg"));
    picture(&png);
    picture(&jpg);
    let (png_bytes, jpg_bytes) = (std::fs::read(&png).unwrap(), std::fs::read(&jpg).unwrap());
    let engine = engine(&d);
    // a.png becomes a.jpg (the original goes); b.jpg is rewritten under its own name.
    let what = ConvertWhat::Image(ImageOptions { quality: 40, ..image_options(ImageFormat::Jpeg) });
    let report = run(&engine, convert(vec![png.clone(), jpg.clone()], what, Output::ReplaceOriginal));
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert_eq!(names(&d), ["a.jpg", "b.jpg"]);
    assert_ne!(std::fs::read(&jpg).unwrap(), jpg_bytes, "re-encoded");
    assert!(leftovers(&d).is_empty(), "{:?}", leftovers(&d));
    let notes = gezik_ops::PendingDeletes::new(d.join("pending-deletes"));
    assert!(notes.restores().is_empty(), "nothing is left noted aside");
    // The trash lists each original under its own name, in its own folder.
    in_the_trash(&png, &png_bytes);
    in_the_trash(&jpg, &jpg_bytes);
    undo(&engine);
    assert_eq!(names(&d), ["a.png", "b.jpg"]);
    assert_eq!(std::fs::read(&png).unwrap(), png_bytes);
    assert_eq!(std::fs::read(&jpg).unwrap(), jpg_bytes);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn remove_location_keeps_each_format_in_place() {
    let d = dir("location");
    let (jpg, png) = (d.join("a.jpg"), d.join("b.png"));
    picture(&jpg);
    picture(&png);
    let jpg_bytes = std::fs::read(&jpg).unwrap();
    let engine = engine(&d);
    let what = ConvertWhat::RemoveLocation(ImageOptions { strip_metadata: true, ..ImageOptions::DEFAULT });
    let report = run(&engine, convert(vec![jpg.clone(), png.clone()], what, Output::ReplaceOriginal));
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert_eq!(names(&d), ["a.jpg", "b.png"]);
    // A JPEG without location data is not re-encoded: the same bytes.
    assert_eq!(std::fs::read(&jpg).unwrap(), jpg_bytes);
    assert_eq!(image::open(&png).unwrap().into_rgb8().dimensions(), (8, 6));
    undo(&engine);
    assert_eq!(std::fs::read(&jpg).unwrap(), jpg_bytes);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn text_replaces_its_original_and_undo_brings_it_back() {
    let d = dir("text");
    let txt = d.join("notes.txt");
    let original = b"one\r\ntwo\r\n".to_vec();
    std::fs::write(&txt, &original).unwrap();
    let binary = d.join("data.txt");
    std::fs::write(&binary, [0u8, 1, 2, 0, 0, 0, 7, 0]).unwrap();
    let engine = engine(&d);
    let task =
        convert(vec![txt.clone(), binary.clone()], ConvertWhat::Text(text_options(Eol::Lf)), Output::ReplaceOriginal);
    let report = run(&engine, task);
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert_eq!(std::fs::read(&txt).unwrap(), b"one\ntwo\n");
    // A binary file is left out, not failed, and stays as it was.
    assert_eq!(report.skipped.len(), 1, "{:?}", report.skipped);
    assert_eq!(report.skipped[0].path, binary);
    assert_eq!(report.skipped[0].message, "looks binary");
    assert_eq!(std::fs::read(&binary).unwrap(), [0u8, 1, 2, 0, 0, 0, 7, 0]);
    assert!(leftovers(&d).is_empty(), "{:?}", leftovers(&d));
    undo(&engine);
    assert_eq!(std::fs::read(&txt).unwrap(), original);
    assert_eq!(names(&d), ["data.txt", "notes.txt"]);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_subfolder_is_made_and_undo_removes_it() {
    let d = dir("subfolder");
    let inputs = vec![d.join("a.png"), d.join("b.bmp")];
    for input in &inputs {
        picture(input);
    }
    let engine = engine(&d);
    let what = ConvertWhat::Image(image_options(ImageFormat::WebpLossless));
    let report = run(&engine, convert(inputs, what, Output::Subfolder));
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert_eq!(names(&d.join("converted")), ["a.webp", "b.webp"]);
    undo(&engine);
    assert_eq!(names(&d), ["a.png", "b.bmp"]);

    // An existing subfolder stays when undone.
    std::fs::create_dir(d.join("converted")).unwrap();
    let what = ConvertWhat::Image(image_options(ImageFormat::Png));
    let report = run(&engine, convert(vec![d.join("b.bmp")], what, Output::Subfolder));
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    undo(&engine);
    assert!(d.join("converted").is_dir());
    assert!(names(&d.join("converted")).is_empty());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn an_existing_output_goes_through_the_conflict_list() {
    let d = dir("conflict");
    let jpg = d.join("a.jpg");
    picture(&jpg);
    std::fs::write(d.join("a.png"), b"keep me").unwrap();
    let engine = engine(&d);
    let what = || ConvertWhat::Image(image_options(ImageFormat::Png));
    let (report, events) = finish_with(
        &engine,
        engine.submit(Box::new(convert(vec![jpg.clone()], what(), Output::SameFolder))),
        Some(Decision::Skip),
    );
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    let asked = events
        .iter()
        .any(|e| matches!(e, Event::Conflicts { conflicts, .. } if conflicts[0].target == d.join("a.png")));
    assert!(asked, "the existing a.png was in the conflict list");
    assert_eq!(std::fs::read(d.join("a.png")).unwrap(), b"keep me");

    // Keep both: a free name.
    let job = engine.submit(Box::new(convert(vec![jpg.clone()], what(), Output::SameFolder)));
    let report = finish_with(&engine, job, Some(Decision::KeepBoth)).0;
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert_eq!(names(&d), ["a (2).png", "a.jpg", "a.png"]);
    assert_eq!(std::fs::read(d.join("a.png")).unwrap(), b"keep me");

    // Replace: the old one goes to the trash, undo brings it back.
    let job = engine.submit(Box::new(convert(vec![jpg.clone()], what(), Output::SameFolder)));
    let report = finish_with(&engine, job, Some(Decision::Replace)).0;
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert!(image::open(d.join("a.png")).is_ok());
    undo(&engine);
    assert_eq!(std::fs::read(d.join("a.png")).unwrap(), b"keep me");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn two_inputs_with_one_output_do_not_overwrite_each_other() {
    let d = dir("same-output");
    let (jpg, png) = (d.join("a.jpg"), d.join("a.png"));
    picture(&jpg);
    picture(&png);
    let engine = engine(&d);
    let what = ConvertWhat::Image(image_options(ImageFormat::WebpLossless));
    let report = run(&engine, convert(vec![jpg.clone(), png.clone()], what, Output::SameFolder));
    assert_eq!(report.failures.len(), 1, "{:?}", report.failures);
    assert_eq!(report.failures[0].path, png);
    assert!(report.failures[0].message.contains("a.webp"), "{:?}", report.failures);
    assert_eq!(names(&d), ["a.jpg", "a.png", "a.webp"]);

    // One input's output is another input: refused rather than raced.
    let what = ConvertWhat::Image(image_options(ImageFormat::Png));
    let report = run(&engine, convert(vec![jpg.clone(), png.clone()], what, Output::ReplaceOriginal));
    assert_eq!(report.failures.len(), 1, "{:?}", report.failures);
    assert_eq!(report.failures[0].path, jpg);
    assert!(jpg.is_file());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn inputs_of_another_kind_are_left_out() {
    let d = dir("left-out");
    picture(&d.join("a.png"));
    std::fs::write(d.join("notes.txt"), b"text").unwrap();
    let engine = engine(&d);
    let what = ConvertWhat::Image(image_options(ImageFormat::Jpeg));
    let report = run(&engine, convert(vec![d.join("a.png"), d.join("notes.txt")], what, Output::SameFolder));
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert_eq!(report.skipped.len(), 1, "{:?}", report.skipped);
    assert_eq!(report.skipped[0].message, "not a picture");
    assert_eq!(names(&d), ["a.jpg", "a.png", "notes.txt"]);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn media_runs_through_ffmpeg_or_says_it_is_needed() {
    let d = dir("media");
    let input = d.join("song.wav");
    std::fs::write(&input, vec![7u8; 10_000]).unwrap();
    let engine = engine(&d);
    let report = run(&engine, convert(vec![input.clone()], ConvertWhat::Media(MediaPreset::Mp3), Output::SameFolder));
    assert_eq!(report.failures.len(), 1, "{:?}", report.failures);
    assert!(is_ffmpeg_needed(&report.failures[0].message), "{:?}", report.failures);

    // The fake where cargo built it: a copy made here could be started while another test's
    // process still holds its handle ("Text file busy" on Linux).
    let ffmpeg = example("fake_ffmpeg");
    let tools = ConvertTools { ffmpeg: find_ffmpeg(&d.join("data"), Some(&ffmpeg)) };
    assert!(tools.ffmpeg.is_some());
    let task = ConvertTask::new(vec![input.clone()], ConvertWhat::Media(MediaPreset::Mp3), Output::SameFolder, tools);
    let report = run(&engine, task);
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert_eq!(std::fs::read(d.join("song.mp3")).unwrap(), b"fake output");
    assert!(leftovers(&d).is_empty(), "{:?}", leftovers(&d));
    undo(&engine);
    assert!(!d.join("song.mp3").exists());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_command_with_an_output_writes_it_and_undo_trashes_it() {
    let d = dir("command-output");
    let input = d.join("a.txt");
    std::fs::write(&input, b"hello").unwrap();
    let engine = engine(&d);
    let spec = command(&["copy", "{in}", "{out}"], Some("{name}-copy.{ext}"));
    let report = run(&engine, CommandTask::new(vec![(input.clone(), false)], spec));
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert_eq!(report.results, [d.join("a-copy.txt")]);
    assert_eq!(std::fs::read(d.join("a-copy.txt")).unwrap(), b"hello");
    assert!(leftovers(&d).is_empty(), "{:?}", leftovers(&d));
    assert_eq!(engine.undo_label().as_deref(), Some("Run command on 1 item"));
    undo(&engine);
    assert_eq!(names(&d), ["a.txt"]);

    // Exit 0 without the output is a failure.
    let spec = command(&["nothing"], Some("{name}-copy.{ext}"));
    let report = run(&engine, CommandTask::new(vec![(input.clone(), false)], spec));
    assert_eq!(report.failures.len(), 1, "{:?}", report.failures);
    assert!(report.failures[0].message.contains("a-copy.txt"), "{:?}", report.failures);
    assert_eq!(names(&d), ["a.txt"]);
    assert!(leftovers(&d).is_empty(), "{:?}", leftovers(&d));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_command_in_place_is_undone_from_the_trashed_original() {
    let d = dir("command-in-place");
    let input = d.join("a.txt");
    std::fs::write(&input, b"hello").unwrap();
    let engine = engine(&d);
    let report = run(&engine, CommandTask::new(vec![(input.clone(), false)], command(&["append", "{in}"], None)));
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert_eq!(std::fs::read(&input).unwrap(), b"hello changed");
    assert!(leftovers(&d).is_empty(), "{:?}", leftovers(&d));
    in_the_trash(&input, b"hello");
    undo(&engine);
    assert_eq!(std::fs::read(&input).unwrap(), b"hello");
    assert_eq!(names(&d), ["a.txt"]);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn special_characters_in_names_pass_through_intact() {
    let d = dir("command-names");
    let name = if cfg!(windows) { "a b; $c & 'd' ğüşİ.txt" } else { "a \"b\"; $c & 'd' ğüşİ `x`.txt" };
    let input = d.join(name);
    std::fs::write(&input, b"x").unwrap();
    let engine = engine(&d);
    let spec = command(&["args", "{out}", "{in}", "{name}", "{ext}", "{dir}"], Some("{name}.log"));
    let report = run(&engine, CommandTask::new(vec![(input.clone(), false)], spec));
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    let log = d.join(format!("{}.log", input.file_stem().unwrap().to_string_lossy()));
    let text = std::fs::read_to_string(&log).unwrap();
    let lines: Vec<&str> = text.split('\n').collect();
    assert_eq!(lines[0], input.to_string_lossy());
    assert_eq!(lines[1], input.file_stem().unwrap().to_string_lossy());
    assert_eq!(lines[2], "txt");
    assert_eq!(lines[3], d.to_string_lossy());
    // It ran in the input's folder.
    assert_eq!(std::fs::canonicalize(lines[4]).unwrap(), std::fs::canonicalize(&d).unwrap());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_failing_command_reports_its_errors_and_leaves_nothing() {
    let d = dir("command-fail");
    let input = d.join("a.txt");
    std::fs::write(&input, b"hello").unwrap();
    let engine = engine(&d);
    let report = run(&engine, CommandTask::new(vec![(input.clone(), false)], command(&["fail"], Some("{name}.out"))));
    assert_eq!(report.failures.len(), 1, "{:?}", report.failures);
    let message = &report.failures[0].message;
    assert!(message.contains("exit code 3") && message.contains("fake tool error 3"), "{message}");
    assert_eq!(names(&d), ["a.txt"]);
    assert!(leftovers(&d).is_empty(), "{:?}", leftovers(&d));

    // In place: the file is untouched and nothing is recorded to undo.
    let label = engine.undo_label();
    let report = run(&engine, CommandTask::new(vec![(input.clone(), false)], command(&["fail"], None)));
    assert_eq!(report.failures.len(), 1, "{:?}", report.failures);
    assert_eq!(std::fs::read(&input).unwrap(), b"hello");
    assert_eq!(engine.undo_label(), label);

    // A program that is not there.
    let mut spec = command(&["copy", "{in}", "{out}"], Some("{name}.out"));
    spec.run[0] = "gezik-missing-tool".into();
    let report = run(&engine, CommandTask::new(vec![(input.clone(), false)], spec));
    assert_eq!(report.failures.len(), 1, "{:?}", report.failures);
    assert_eq!(report.failures[0].message, "gezik-missing-tool not found");
    assert_eq!(names(&d), ["a.txt"]);

    // Cancelled while it runs: it is ended and its unfinished output goes.
    let spec = command(&["hang", "{out}"], Some("{name}.out"));
    let job = engine.submit(Box::new(CommandTask::new(vec![(input.clone(), false)], spec)));
    std::thread::sleep(Duration::from_millis(300));
    engine.cancel(job);
    let report = finish_with(&engine, job, None).0;
    assert!(report.cancelled);
    assert_eq!(names(&d), ["a.txt"]);
    assert!(leftovers(&d).is_empty(), "{:?}", leftovers(&d));
    let _ = std::fs::remove_dir_all(&d);
}

/// Waits up to 30 s for `ready`.
fn wait(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The lines of a log the fakes write (none while it is missing).
fn lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path).unwrap_or_default().lines().map(str::to_owned).collect()
}

#[test]
fn a_command_that_names_its_output_itself_writes_into_outdir() {
    let d = dir("command-outdir");
    let input = d.join("report.docx");
    std::fs::write(&input, b"doc").unwrap();
    let engine = engine(&d);
    // As the template's LibreOffice example: `--outdir {outdir}`, the tool picks the name.
    let spec = || command(&["todir", "{outdir}", "{in}", "pdf"], Some("{name}.pdf"));
    let report = run(&engine, CommandTask::new(vec![(input.clone(), false)], spec()));
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert_eq!(report.results, [d.join("report.pdf")]);
    assert_eq!(std::fs::read(d.join("report.pdf")).unwrap(), b"from the tool");
    assert!(leftovers(&d).is_empty(), "{:?}", leftovers(&d));
    undo(&engine);
    assert_eq!(names(&d), ["report.docx"]);

    // "Keep both" with an existing report.pdf: the tool still writes report.pdf, but in its
    // own folder, and Gezik moves it to report (2).pdf; the kept file is never overwritten.
    std::fs::write(d.join("report.pdf"), b"keep me").unwrap();
    let job = engine.submit(Box::new(CommandTask::new(vec![(input.clone(), false)], spec())));
    let report = finish_with(&engine, job, Some(Decision::KeepBoth)).0;
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert_eq!(names(&d), ["report (2).pdf", "report.docx", "report.pdf"]);
    assert_eq!(std::fs::read(d.join("report.pdf")).unwrap(), b"keep me");
    assert_eq!(std::fs::read(d.join("report (2).pdf")).unwrap(), b"from the tool");
    assert!(leftovers(&d).is_empty(), "{:?}", leftovers(&d));
    undo(&engine);
    assert_eq!(names(&d), ["report.docx", "report.pdf"]);
    assert_eq!(std::fs::read(d.join("report.pdf")).unwrap(), b"keep me");

    // A tool that writes another name than `output` says: a failure, nothing left behind.
    let spec = command(&["todir", "{outdir}", "{in}", "odt"], Some("{name}.txt"));
    let report = run(&engine, CommandTask::new(vec![(input.clone(), false)], spec));
    assert_eq!(report.failures.len(), 1, "{:?}", report.failures);
    assert!(report.failures[0].message.contains("made no report.txt"), "{:?}", report.failures);
    assert_eq!(names(&d), ["report.docx", "report.pdf"]);
    assert!(leftovers(&d).is_empty(), "{:?}", leftovers(&d));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn pausing_ends_a_command_and_runs_it_again_once_resumed() {
    let d = dir("command-pause");
    let control = dir("command-pause-control");
    let (hold, log) = (control.join("hold"), control.join("log"));
    let input = d.join("a.txt");
    std::fs::write(&input, b"hello").unwrap();
    let engine = engine(&d);
    let path = |p: &Path| p.to_string_lossy().into_owned();

    // With an output.
    std::fs::write(&hold, b"").unwrap();
    let spec = command(&["hold", &path(&hold), &path(&log), "{out}"], Some("{name}.out"));
    let job = engine.submit(Box::new(CommandTask::new(vec![(input.clone(), false)], spec)));
    wait("the command to start", || lines(&log).len() == 1);
    engine.pause(job);
    let pid: u32 = lines(&log)[0].parse().unwrap();
    wait("the command to be ended", || !gezik_platform::process_alive(pid));
    wait("its folder to go", || leftovers(&d).is_empty());
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(lines(&log).len(), 1, "not started again while paused");
    std::fs::remove_file(&hold).unwrap();
    engine.resume(job);
    let report = finish_with(&engine, job, None).0;
    assert!(report.failures.is_empty() && !report.cancelled, "{:?}", report.failures);
    assert_eq!(lines(&log).len(), 2, "started again from the start");
    assert_eq!(std::fs::read(d.join("a.out")).unwrap(), b" half");
    assert!(leftovers(&d).is_empty(), "{:?}", leftovers(&d));

    // In place: the file is put back as it was, and the command runs on it again.
    std::fs::remove_file(&log).unwrap();
    std::fs::write(&hold, b"").unwrap();
    let spec = command(&["hold", &path(&hold), &path(&log), "{in}"], None);
    let job = engine.submit(Box::new(CommandTask::new(vec![(input.clone(), false)], spec)));
    wait("the command to change the file", || std::fs::read(&input).is_ok_and(|b| b == b"hello half"));
    engine.pause(job);
    wait("the file to be put back", || std::fs::read(&input).is_ok_and(|b| b == b"hello"));
    std::fs::remove_file(&hold).unwrap();
    engine.resume(job);
    let report = finish_with(&engine, job, None).0;
    assert!(report.failures.is_empty() && !report.cancelled, "{:?}", report.failures);
    assert_eq!(lines(&log).len(), 2);
    assert_eq!(std::fs::read(&input).unwrap(), b"hello half");
    undo(&engine);
    assert_eq!(std::fs::read(&input).unwrap(), b"hello");

    // Cancelled while paused: it ends, and nothing is left.
    std::fs::remove_file(&log).unwrap();
    std::fs::write(&hold, b"").unwrap();
    let spec = command(&["hold", &path(&hold), &path(&log), "{out}"], Some("{name}.out2"));
    let job = engine.submit(Box::new(CommandTask::new(vec![(input.clone(), false)], spec)));
    wait("the command to start", || lines(&log).len() == 1);
    engine.pause(job);
    wait("its folder to go", || leftovers(&d).is_empty());
    engine.cancel(job);
    let report = finish_with(&engine, job, None).0;
    assert!(report.cancelled);
    assert_eq!(lines(&log).len(), 1);
    assert!(!d.join("a.out2").exists());
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&control);
}

#[test]
fn pausing_ends_ffmpeg_and_the_file_starts_over_without_counting_twice() {
    let d = dir("media-pause");
    let input = d.join("song.wav");
    // The fake ffprobe prints the input's text: a one-second file (padded, to count bytes).
    let mut text = b"1.0".to_vec();
    text.resize(100_003, b'\n');
    std::fs::write(&input, &text).unwrap();
    let (hold, log) = (d.join("song.wav.hold"), d.join("song.wav.log"));
    std::fs::write(&hold, b"").unwrap();
    let fake = example("fake_ffmpeg");
    let ff = gezik_batch::convert::ffmpeg::Ffmpeg { ffmpeg: fake.clone(), ffprobe: Some(fake), version: Some((9, 0)) };
    let tools = ConvertTools { ffmpeg: Some(ff) };
    let engine = engine(&d);
    let task = ConvertTask::new(vec![input.clone()], ConvertWhat::Media(MediaPreset::Mp3), Output::SameFolder, tools);
    let job = engine.submit(Box::new(task));
    let mut events = Vec::new();
    wait("ffmpeg to start", || lines(&log).len() == 1);
    // Its first progress is counted before the pause.
    wait("the first try's progress", || {
        events.extend(engine.drain());
        events.iter().any(|e| matches!(e, Event::Progress { job: j, progress } if *j == job && progress.bytes_done > 0))
    });
    engine.pause(job);
    let pid: u32 = lines(&log)[0].parse().unwrap();
    wait("ffmpeg to be ended", || !gezik_platform::process_alive(pid));
    wait("its unfinished output to go", || leftovers(&d).is_empty());
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(lines(&log).len(), 1, "not started again while paused");
    // Resumed with the hold still there: the second try waits too, so its progress shows.
    engine.resume(job);
    wait("ffmpeg to start again", || lines(&log).len() == 2);
    std::thread::sleep(Duration::from_millis(400));
    events.extend(engine.drain());
    std::fs::remove_file(&hold).unwrap();
    let (report, rest) = finish_with(&engine, job, None);
    events.extend(rest);
    assert!(report.failures.is_empty() && !report.cancelled, "{:?}", report.failures);
    assert_eq!(std::fs::read(d.join("song.mp3")).unwrap(), b"fake output");
    let progress: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::Progress { job: j, progress } if *j == job => Some(progress.clone()),
            _ => None,
        })
        .collect();
    assert!(progress.iter().any(|p| p.bytes_done > 0), "{progress:?}");
    assert!(progress.iter().all(|p| p.bytes_done <= p.bytes_total), "counted twice: {progress:?}");
    // The file starts over after the pause, and so does what the bar counted for it.
    let went_back = progress.windows(2).any(|pair| pair[1].bytes_done < pair[0].bytes_done);
    assert!(went_back, "the bar kept the first try's bytes: {progress:?}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_chosen_folder_is_made_with_its_missing_parents_and_a_failure_is_said_once() {
    let d = dir("folder-parents");
    let inputs = vec![d.join("a.png"), d.join("b.png")];
    for input in &inputs {
        picture(input);
    }
    let engine = engine(&d);
    let out = d.join("out").join("2026").join("pictures");
    let what = || ConvertWhat::Image(image_options(ImageFormat::Jpeg));
    let report = run(&engine, convert(inputs.clone(), what(), Output::Folder(out.clone())));
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert_eq!(names(&out), ["a.jpg", "b.jpg"]);
    // One undo removes the pictures and every folder the job made.
    undo(&engine);
    assert_eq!(names(&d), ["a.png", "b.png"]);

    // A folder that cannot be made (a file is where its parent should be): one failure, and
    // the pictures that would go into it are left out with a note.
    std::fs::write(d.join("blocker"), b"a file").unwrap();
    let out = d.join("blocker").join("pictures");
    let report = run(&engine, convert(inputs, what(), Output::Folder(out.clone())));
    assert_eq!(report.failures.len(), 1, "{:?}", report.failures);
    assert_eq!(report.failures[0].path, out);
    assert_eq!(report.skipped.len(), 2, "{:?}", report.skipped);
    assert!(report.skipped.iter().all(|s| s.message.contains("output folder")), "{:?}", report.skipped);
    assert_eq!(names(&d), ["a.png", "b.png", "blocker"]);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_files_command_runs_once_on_every_item_in_their_folder_and_leaves_nothing_to_undo() {
    let d = dir("command-files");
    let names = ["a b&c;d.txt", "-x.txt", "ş 'q'.txt"];
    let inputs: Vec<(PathBuf, bool)> = names
        .iter()
        .map(|name| {
            let path = d.join(name);
            std::fs::write(&path, b"x").unwrap();
            (path, false)
        })
        .collect();
    std::fs::create_dir(d.join("sub")).unwrap();
    let mut all = inputs.clone();
    all.push((d.join("sub"), true));
    let engine = engine(&d);
    let report = run(&engine, CommandTask::new(all, command(&["args", "list.log", "{files}", "{dir}"], None)));
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert_eq!(report.skipped.len(), 1, "the folder is not for it");
    let text = std::fs::read_to_string(d.join("list.log")).unwrap();
    let lines: Vec<&str> = text.split('\n').collect();
    for (i, (path, _)) in inputs.iter().enumerate() {
        assert_eq!(lines[i], path.to_string_lossy(), "one argument each");
    }
    assert_eq!(lines[3], d.to_string_lossy());
    assert_eq!(std::fs::canonicalize(lines[4]).unwrap(), std::fs::canonicalize(&d).unwrap(), "it ran in their folder");
    assert_eq!(engine.undo_label(), None, "nothing to undo");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_files_command_past_the_command_line_limit_does_not_run() {
    let d = dir("command-files-long");
    let long = "x".repeat(200);
    let spec = command(&["args", "list.log", "{files}"], None);
    let count = gezik_platform::process::command_line_limit(&spec.run[0]) / 200 + 10;
    // The plan of a {files} run reads no item: these need not exist.
    // First a folder, which the command does not take.
    let inputs: Vec<(PathBuf, bool)> = std::iter::once((d.join("sub"), true))
        .chain((0..count).map(|i| (d.join(format!("{long}{i}.txt")), false)))
        .collect();
    let engine = engine(&d);
    let report = run(&engine, CommandTask::new(inputs, spec));
    assert_eq!(report.failures.len(), 1, "{:?}", report.failures);
    assert!(report.failures[0].message.contains("Too many items for one run of Fake"), "{:?}", report.failures);
    assert_eq!(report.failures[0].path, d.join(format!("{long}0.txt")), "told on the first item it takes");
    assert!(!d.join("list.log").exists());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn pausing_does_not_end_a_files_command_but_cancelling_does() {
    let d = dir("command-files-pause");
    let control = dir("command-files-pause-control");
    let (hold, log) = (control.join("hold"), control.join("log"));
    let input = d.join("a.txt");
    std::fs::write(&input, b"hello").unwrap();
    let engine = engine(&d);
    let path = |p: &Path| p.to_string_lossy().into_owned();

    // Paused: it goes on, and is not started again.
    std::fs::write(&hold, b"").unwrap();
    let spec = || command(&["hold", &path(&hold), &path(&log), "{files}"], None);
    let job = engine.submit(Box::new(CommandTask::new(vec![(input.clone(), false)], spec())));
    wait("the command to start", || lines(&log).len() == 1);
    engine.pause(job);
    let pid: u32 = lines(&log)[0].parse().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(gezik_platform::process_alive(pid), "a pause does not end it");
    std::fs::remove_file(&hold).unwrap();
    wait("the command to end", || !gezik_platform::process_alive(pid));
    engine.resume(job);
    let report = finish_with(&engine, job, None).0;
    assert!(report.failures.is_empty() && !report.cancelled, "{:?}", report.failures);
    assert_eq!(lines(&log).len(), 1, "run once");
    assert_eq!(std::fs::read(&input).unwrap(), b"hello half");
    assert_eq!(engine.undo_label(), None, "nothing to undo");

    // Cancelled: it ends.
    std::fs::remove_file(&log).unwrap();
    std::fs::write(&hold, b"").unwrap();
    let job = engine.submit(Box::new(CommandTask::new(vec![(input.clone(), false)], spec())));
    wait("the command to start", || lines(&log).len() == 1);
    let pid: u32 = lines(&log)[0].parse().unwrap();
    engine.cancel(job);
    let report = finish_with(&engine, job, None).0;
    assert!(report.cancelled);
    wait("the command to be ended", || !gezik_platform::process_alive(pid));
    assert_eq!(lines(&log).len(), 1);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&control);
}
