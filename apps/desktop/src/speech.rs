use crate::{
    keyword_mute::{self, Segment},
    mute_media::{self as media, Media},
    runtime,
};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

const STEP: u64 = 90_000;
const OVERLAP: u64 = 2_000;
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
    let dir = tempfile::tempdir().map_err(|err| err.to_string())?;
    let wav = dir.path().join("speech.wav");
    let output = dir.path().join("transcript");
    let total = media.duration.div_ceil(STEP);
    let mut result = Vec::new();
    for index in 0..total {
        if pause.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let origin = (index * STEP).saturating_sub(OVERLAP);
        let end = ((index + 1) * STEP + OVERLAP).min(media.duration);
        let cache_file = folder.join(format!("{path_id:016x}-{index}.json"));
        let cached = fs::read(&cache_file)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .filter(|entry| entry["key"] == key);
        let entry = if let Some(entry) = cached {
            entry
        } else {
            media::checked(
                media::ffmpeg()
                    .args([
                        "-nostdin",
                        "-v",
                        "error",
                        "-y",
                        "-ss",
                        &media::seconds(origin),
                        "-i",
                    ])
                    .arg(&media.path)
                    .args([
                        "-t",
                        &media::seconds(end - origin),
                        "-map",
                        "0:a:0",
                        "-ar",
                        "16000",
                        "-ac",
                        "1",
                        "-c:a",
                        "pcm_s16le",
                    ])
                    .arg(&wav),
            )?;
            media::checked(
                runtime::command(&cli)
                    .arg("-m")
                    .arg(&model)
                    .arg("-f")
                    .arg(&wav)
                    .args([
                        "-l",
                        "zh",
                        "-ng",
                        "-ojf",
                        "-np",
                        "-nfa",
                        "-dtw",
                        "small",
                        "--prompt",
                        "以下为简体中文的普通话转录。",
                    ])
                    .arg("-of")
                    .arg(&output),
            )?;
            let bytes = fs::read(output.with_extension("json")).map_err(|err| err.to_string())?;
            let transcript: Value =
                keyword_mute::decode_transcript(&bytes).map_err(|err| err.to_string())?;
            keyword_mute::segments(&transcript, origin, end)?;
            let entry = json!({"key":key,"result":transcript});
            let mut pending =
                tempfile::NamedTempFile::new_in(&folder).map_err(|err| err.to_string())?;
            pending
                .write_all(entry.to_string().as_bytes())
                .map_err(|err| err.to_string())?;
            pending
                .persist(&cache_file)
                .map_err(|err| err.to_string())?;
            entry
        };
        result.extend(keyword_mute::segments(&entry["result"], origin, end)?);
        progress(index + 1, total);
    }
    Ok(Some(result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyword_mute::Edits;

    #[test]
    #[ignore = "requires local Whisper and the real Mandarin sales clip"]
    fn real_sales_clip() {
        let source =
            PathBuf::from(env::var_os("OPENCUT_TEST_MEDIA").expect("provide the sales clip"));
        let media = Media::open(source).unwrap();
        let paused = AtomicBool::new(false);
        let transcript = transcribe(&media, &paused, |done, total| {
            eprintln!("recognition {done}/{total}")
        })
        .unwrap()
        .unwrap();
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
