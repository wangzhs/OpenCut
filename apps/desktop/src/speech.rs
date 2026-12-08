use crate::{
    keyword_mute::{self, Segment},
    mute_media::{self as media, Media},
    runtime,
};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::Stdio,
    sync::atomic::{AtomicBool, Ordering},
};

const STEP: u64 = 90_000;
const OVERLAP: u64 = 2_000;
const BATCH_SIZE: usize = 6;
const MODEL: &str = "ggml-small.bin";

fn executable(name: &str) -> Option<PathBuf> {
    env::var_os("PATH")
        .into_iter()
        .flat_map(|paths| env::split_paths(&paths).collect::<Vec<_>>())
        .chain([
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
        ])
        .map(|folder| folder.join(name))
        .find(|path| path.is_file())
}

fn configuration() -> Result<(PathBuf, PathBuf, PathBuf), String> {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let bundled_cli = repo.join("target/keyword-mute-engine/build/bin/whisper-cli");
    let cli = env::var_os("OPENCUT_WHISPER_CLI")
        .map(PathBuf::from)
        .or_else(|| runtime::bundled("tools/whisper/whisper-cli.exe"))
        .or_else(|| bundled_cli.is_file().then_some(bundled_cli))
        .or_else(|| {
            executable(if cfg!(windows) {
                "whisper-cli.exe"
            } else {
                "whisper-cli"
            })
        })
        .ok_or("缺少 whisper-cli，请按桌面端 README 配置识别程序")?;
    let local_model = repo.join("target/keyword-mute-model").join(MODEL);
    let cache = env::var_os("OPENCUT_CACHE_DIR")
        .map(PathBuf::from)
        .or_else(|| dirs::cache_dir().map(|path| path.join("OpenCut")))
        .ok_or("无法定位识别缓存目录")?;
    let model = env::var_os("OPENCUT_WHISPER_MODEL")
        .map(PathBuf::from)
        .or_else(|| runtime::bundled("models/ggml-small.bin"))
        .unwrap_or_else(|| {
            if local_model.is_file() {
                local_model
            } else {
                cache.join(MODEL)
            }
        });
    if !model.is_file() {
        return Err("缺少 Whisper Small 模型，请按桌面端 README 配置模型文件".into());
    }
    Ok((cli, model, cache))
}

fn fingerprint(path: &Path) -> Result<Value, String> {
    let metadata = fs::metadata(path).map_err(|err| err.to_string())?;
    let changed = metadata
        .modified()
        .map_err(|err| err.to_string())?
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|err| err.to_string())?;
    Ok(json!([
        path,
        metadata.len(),
        changed.as_secs(),
        changed.subsec_nanos()
    ]))
}

struct Chunk {
    index: u64,
    start: u64,
    through: u64,
    origin: u64,
    end: u64,
    cache: PathBuf,
}

impl Chunk {
    fn new(index: u64, duration: u64, folder: &Path, path_id: u64) -> Self {
        let start = index * STEP;
        let through = (start + STEP).min(duration);
        Self {
            index,
            start,
            through,
            origin: start.saturating_sub(OVERLAP),
            end: (through + OVERLAP).min(duration),
            cache: folder.join(format!("{path_id:016x}-{index}.json")),
        }
    }

    fn wav(&self, folder: &Path) -> PathBuf {
        folder.join(format!("segment-{}.wav", self.index))
    }

    fn output(&self, folder: &Path) -> PathBuf {
        folder.join(format!("transcript-{}", self.index))
    }

    fn extract(&self, media: &Media, folder: &Path) -> Result<(), String> {
        media::checked(
            media::ffmpeg()
                .args([
                    "-nostdin",
                    "-v",
                    "error",
                    "-ss",
                    &media::seconds(self.origin),
                    "-i",
                ])
                .arg(&media.path)
                .args([
                    "-t",
                    &media::seconds(self.end - self.origin),
                    "-map",
                    "0:a:0",
                    "-ar",
                    "16000",
                    "-ac",
                    "1",
                    "-c:a",
                    "pcm_s16le",
                ])
                .arg(self.wav(folder)),
        )?;
        Ok(())
    }

    fn save(&self, folder: &Path, key: &Value) -> Result<Vec<Segment>, String> {
        let bytes = fs::read(self.output(folder).with_extension("json"))
            .map_err(|err| format!("无法读取第 {} 段识别结果：{err}", self.index + 1))?;
        let transcript = keyword_mute::decode_transcript(&bytes).map_err(|err| err.to_string())?;
        let segments = keyword_mute::segments(&transcript, self.origin, self.end)?;
        let mut pending =
            tempfile::NamedTempFile::new_in(self.cache.parent().expect("cache folder"))
                .map_err(|err| err.to_string())?;
        serde_json::to_writer(&mut pending, &json!({"key": key, "result": transcript}))
            .map_err(|err| err.to_string())?;
        pending
            .persist(&self.cache)
            .map_err(|err| err.to_string())?;
        Ok(segments)
    }
}

enum RecognitionEvent {
    Progress(u64),
    Complete,
}

fn recognize_batch(
    cli: &Path,
    model: &Path,
    folder: &Path,
    chunks: &[Chunk],
    pause: &AtomicBool,
    mut on_event: impl FnMut(&Chunk, RecognitionEvent) -> Result<(), String>,
) -> Result<bool, String> {
    let mut command = runtime::command(cli);
    command.arg("-m").arg(model).args([
        "-l",
        "zh",
        "-ng",
        "-ojf",
        "-pp",
        "-nfa",
        "-dtw",
        "small",
        "--prompt",
        "以下为简体中文的普通话转录。",
    ]);
    for chunk in chunks {
        command
            .arg("-f")
            .arg(chunk.wav(folder))
            .arg("-of")
            .arg(chunk.output(folder));
    }
    let mut child = command
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("无法启动语音识别程序：{err}"))?;
    let mut stderr = BufReader::new(child.stderr.take().expect("piped stderr"));
    let parsed = (|| {
        let mut line = Vec::new();
        let mut diagnostic = String::new();
        let mut chunks = chunks.iter();
        let mut active = None;
        while stderr
            .read_until(b'\n', &mut line)
            .map_err(|err| err.to_string())?
            > 0
        {
            let text = String::from_utf8_lossy(&line);
            if let Some((path, _)) = text
                .strip_prefix("main: processing '")
                .and_then(|line| line.rsplit_once("' ("))
            {
                // The previous JSON file is closed before the CLI starts the next input.
                if let Some(chunk) = active.take() {
                    on_event(chunk, RecognitionEvent::Complete)?;
                }
                if pause.load(Ordering::Relaxed) {
                    return Ok(false);
                }
                let chunk = chunks.next().ok_or("识别程序返回了额外的音频段")?;
                if Path::new(path).file_name() != chunk.wav(folder).file_name() {
                    return Err(format!("识别程序跳过了第 {} 段音频", chunk.index + 1));
                }
                active = Some(chunk);
            } else if let Some(percent) = text
                .strip_prefix("whisper_print_progress_callback: progress = ")
                .and_then(|line| line.trim().strip_suffix('%')?.trim().parse::<u64>().ok())
            {
                if let Some(chunk) = active {
                    let at = chunk.origin + (chunk.end - chunk.origin) * percent.min(100) / 100;
                    on_event(
                        chunk,
                        RecognitionEvent::Progress(at.clamp(chunk.start, chunk.through - 1)),
                    )?;
                }
            } else if !text.trim().is_empty() {
                diagnostic = text.trim().to_owned();
            }
            line.clear();
        }
        let status = child.wait().map_err(|err| err.to_string())?;
        if !status.success() {
            return Err(format!("语音识别失败（{status}）：{diagnostic}"));
        }
        if let Some(chunk) = active {
            on_event(chunk, RecognitionEvent::Complete)?;
        }
        if chunks.len() != 0 {
            return Err("识别程序未处理全部音频段".into());
        }
        Ok(true)
    })();
    if !matches!(parsed, Ok(true)) {
        let _ = child.kill();
        let _ = child.wait();
    }
    parsed
}

/// Reports the analyzed position and the amount newly recognized, in milliseconds.
pub(crate) fn transcribe(
    media: &Media,
    pause: &AtomicBool,
    mut progress: impl FnMut(u64, u64),
) -> Result<Option<Vec<Segment>>, String> {
    let (cli, model, cache) = configuration()?;
    let key = json!([
        "zh-small-dtw-cpu-2",
        STEP,
        OVERLAP,
        fingerprint(&media.path)?,
        fingerprint(&model)?,
        fingerprint(&cli)?
    ]);
    let folder = cache.join("transcripts");
    fs::create_dir_all(&folder).map_err(|err| err.to_string())?;
    let path_id = key
        .to_string()
        .bytes()
        .fold(14695981039346656037u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(1099511628211)
        });
    let total = media.duration.div_ceil(STEP);
    let mut result = Vec::new();
    let mut index = 0;
    let mut newly_recognized = 0;
    while index < total {
        if pause.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let chunk = Chunk::new(index, media.duration, &folder, path_id);
        let cached = fs::read(&chunk.cache)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .filter(|entry| entry["key"] == key);
        if let Some(entry) = cached {
            result.extend(keyword_mute::segments(
                &entry["result"],
                chunk.origin,
                chunk.end,
            )?);
            progress(chunk.through, newly_recognized);
            index += 1;
            continue;
        }

        let dir = tempfile::tempdir().map_err(|err| err.to_string())?;
        let mut batch = vec![chunk];
        for following in (index + 1..total).take(BATCH_SIZE - 1) {
            let chunk = Chunk::new(following, media.duration, &folder, path_id);
            if chunk.cache.is_file() {
                break;
            }
            batch.push(chunk);
        }
        for chunk in &batch {
            if pause.load(Ordering::Relaxed) {
                return Ok(None);
            }
            chunk.extract(media, dir.path())?;
        }
        if pause.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let finished = recognize_batch(&cli, &model, dir.path(), &batch, pause, |chunk, event| {
            let through = match event {
                RecognitionEvent::Progress(at) => at,
                RecognitionEvent::Complete => {
                    result.extend(chunk.save(dir.path(), &key)?);
                    chunk.through
                }
            };
            let analyzed = newly_recognized + through - chunk.start;
            if matches!(event, RecognitionEvent::Complete) {
                newly_recognized = analyzed;
            }
            progress(through, analyzed);
            Ok(())
        })?;
        if !finished {
            return Ok(None);
        }
        index += batch.len() as u64;
    }
    Ok(Some(result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyword_mute::Edits;

    #[test]
    #[ignore = "requires local Whisper and the real Mandarin sales clip"]
    fn batch_pauses_after_saving_current_chunk() {
        let source =
            PathBuf::from(env::var_os("OPENCUT_TEST_MEDIA").expect("provide the sales clip"));
        let media = Media::open(source).unwrap();
        let (cli, model, _) = configuration().unwrap();
        let scratch = tempfile::tempdir().unwrap();
        let folder = scratch.path();
        let first = Chunk::new(0, 5_000, folder, 0);
        let second = Chunk {
            index: 1,
            cache: folder.join("second.json"),
            ..Chunk::new(0, 5_000, folder, 0)
        };
        let batch = [first, second];
        for chunk in &batch {
            chunk.extract(&media, folder).unwrap();
        }
        let paused = AtomicBool::new(false);
        let key = json!("pause smoke test");
        let complete = recognize_batch(&cli, &model, folder, &batch, &paused, |chunk, event| {
            if matches!(event, RecognitionEvent::Complete) {
                chunk.save(folder, &key)?;
                paused.store(true, Ordering::Relaxed);
            }
            Ok(())
        })
        .unwrap();
        assert!(!complete);
        let saved_first = fs::read(&batch[0].cache).unwrap();
        assert!(!batch[1].cache.exists());
        // Start the unfinished input again and keep the saved first segment.
        paused.store(false, Ordering::Relaxed);
        assert!(
            recognize_batch(
                &cli,
                &model,
                folder,
                &batch[1..],
                &paused,
                |chunk, event| {
                    if matches!(event, RecognitionEvent::Complete) {
                        chunk.save(folder, &key)?;
                    }
                    Ok(())
                }
            )
            .unwrap()
        );
        assert_eq!(fs::read(&batch[0].cache).unwrap(), saved_first);
        assert!(batch[1].cache.is_file());
    }

    #[test]
    #[ignore = "requires local Whisper and the real Mandarin sales clip"]
    fn real_sales_clip() {
        let source =
            PathBuf::from(env::var_os("OPENCUT_TEST_MEDIA").expect("provide the sales clip"));
        let media = Media::open(source).unwrap();
        let paused = AtomicBool::new(false);
        let mut updates = Vec::new();
        let transcript = transcribe(&media, &paused, |position, newly_recognized| {
            updates.push((position, newly_recognized));
            eprintln!(
                "recognized {position}/{} ms ({newly_recognized} ms new)",
                media.duration
            );
        })
        .unwrap()
        .unwrap();
        assert_eq!(updates.last().unwrap().0, media.duration);
        assert!(updates.windows(2).all(|pair| pair[0].0 <= pair[1].0));
        if media.duration >= STEP && updates.iter().find(|update| update.0 >= STEP).unwrap().1 > 0 {
            assert!(updates.iter().any(|update| (1..STEP).contains(&update.0)));
        }
        let hits = keyword_mute::find(&keyword_mute::words("大米，小麦"), &transcript);
        assert!(
            hits.iter()
                .filter(|hit| hit.word == "大米" && hit.precise)
                .count()
                >= 2
        );
        assert!(keyword_mute::find(&keyword_mute::words("火星挖掘机"), &transcript).is_empty());
        for hit in &hits {
            eprintln!("{}: {:?} ({})", hit.word, hit.span, hit.precise);
        }

        let mut edits = Edits::default();
        edits.apply(hits.iter().filter(|hit| hit.checked).map(|hit| hit.span));
        let scratch = tempfile::tempdir().unwrap();
        let video = scratch.path().join("muted.mov");
        media.export(&edits.applied, &video).unwrap();
        let muted = Media::open(video.clone()).unwrap();
        assert_eq!(muted.duration, media.duration);
        let fingerprints = |path: &Path| {
            media::checked(
                media::ffmpeg()
                    .args(["-v", "error", "-i"])
                    .arg(path)
                    .args(["-map", "0:v:0", "-f", "framemd5", "-"]),
            )
            .unwrap()
            .stdout
        };
        assert!(fingerprints(&media.path) == fingerprints(&video));
        let first = edits.applied[0];
        let samples = |path| {
            media::checked(
                media::ffmpeg()
                    .args([
                        "-v",
                        "error",
                        "-ss",
                        &media::seconds(first.start + 10),
                        "-i",
                    ])
                    .arg(path)
                    .args([
                        "-t",
                        &media::seconds(first.end - first.start - 20),
                        "-map",
                        "0:a:0",
                        "-f",
                        "s16le",
                        "-",
                    ]),
            )
            .unwrap()
            .stdout
        };
        assert!(samples(&media.path).iter().any(|byte| *byte != 0));
        let output = samples(&video);
        assert!(!output.is_empty() && output.iter().all(|byte| *byte == 0));

        let wave = scratch.path().join("source.wav");
        media::checked(
            media::ffmpeg()
                .args(["-v", "error", "-i"])
                .arg(&media.path)
                .args(["-map", "0:a:0", "-c:a", "pcm_s24le"])
                .arg(&wave),
        )
        .unwrap();
        let audio = Media::open(wave).unwrap();
        assert!(!audio.video);
        let exported = scratch.path().join("muted.wav");
        audio.export(&edits.applied, &exported).unwrap();
        assert_eq!(
            Media::open(exported.clone()).unwrap().duration,
            audio.duration
        );
        assert!(samples(&exported).iter().all(|byte| *byte == 0));
    }
}
