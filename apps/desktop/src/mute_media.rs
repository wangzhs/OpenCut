use crate::{keyword_mute::Span, runtime};
use serde_json::Value;
use std::{
    io::{BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
};

fn tool(name: &str) -> Command {
    if let Some(path) = runtime::bundled(format!("tools/ffmpeg/{name}.exe")) {
        return runtime::command(path);
    }
    for directory in ["/opt/homebrew/bin", "/usr/local/bin"] {
        let path = Path::new(directory).join(name);
        if path.is_file() {
            return Command::new(path);
        }
    }
    runtime::command(name)
}

pub(crate) fn ffmpeg() -> Command {
    tool("ffmpeg")
}

pub(crate) fn checked(command: &mut Command) -> Result<Output, String> {
    let result = command
        .output()
        .map_err(|e| format!("{:?}：{e}", command.get_program()))?;
    if result.status.success() {
        Ok(result)
    } else {
        let message = String::from_utf8_lossy(&result.stderr);
        if message.trim().is_empty() {
            Err(format!(
                "{:?} 执行失败（{}）",
                command.get_program(),
                result.status
            ))
        } else {
            Err(message.trim().to_owned())
        }
    }
}

#[derive(Clone)]
pub(crate) struct Media {
    pub path: PathBuf,
    pub duration: u64,
    pub video: bool,
}

impl Media {
    pub fn open(path: PathBuf) -> Result<Self, String> {
        let data = checked(
            tool("ffprobe")
                .args([
                    "-v",
                    "error",
                    "-show_entries",
                    "stream=codec_type,start_time:format=duration",
                    "-of",
                    "json",
                ])
                .arg(&path),
        )?;
        let info: Value = serde_json::from_slice(&data.stdout).map_err(|e| e.to_string())?;
        let streams = info["streams"].as_array().ok_or("缺少音视频流")?;
        let audio = streams
            .iter()
            .find(|s| s["codec_type"] == "audio")
            .ok_or("文件没有音轨")?;
        let video = streams.iter().find(|s| s["codec_type"] == "video");
        for stream in std::iter::once(audio).chain(video) {
            if stream["start_time"]
                .as_str()
                .and_then(|v| v.parse::<f64>().ok())
                .is_some_and(|v| v.abs() > 0.000001)
            {
                return Err("暂只支持音频和视频流从零时刻开始的文件".into());
            }
        }
        let seconds = info["format"]["duration"]
            .as_str()
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v > 0.)
            .ok_or("无法读取素材时长")?;
        Ok(Self {
            path,
            duration: (seconds * 1000.).round() as u64,
            video: video.is_some(),
        })
    }

    pub fn export(&self, spans: &[Span], destination: &Path) -> Result<(), String> {
        if destination.exists() {
            return Err("请选择新的文件名，已有文件会保留".into());
        }
        let parent = destination.parent().ok_or("导出目录无效")?;
        let tmp = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
        let mut filter = tempfile::NamedTempFile::new().map_err(|e| e.to_string())?;
        filter
            .write_all(audio_filter(spans, 0).as_bytes())
            .map_err(|e| e.to_string())?;
        let mut cmd = ffmpeg();
        cmd.args(["-nostdin", "-v", "error", "-y", "-i"])
            .arg(&self.path);
        if self.video {
            cmd.args(["-map", "0:v:0", "-c:v", "copy"]);
        }
        cmd.args([
            "-map",
            "0:a:0",
            "-c:a",
            if self.video { "alac" } else { "pcm_s24le" },
            "-/af",
        ])
        .arg(filter.path())
        .args(["-f", if self.video { "mov" } else { "wav" }]);
        if !self.video {
            cmd.args(["-rf64", "auto"]);
        }
        cmd.arg(tmp.path());
        checked(&mut cmd)?;
        tmp.persist_noclobber(destination)
            .map_err(|e| e.error.to_string())?;
        Ok(())
    }

    pub fn frame(&self, at: u64) -> Result<Vec<u8>, String> {
        let output = checked(
            ffmpeg()
                .args(["-nostdin", "-v", "error", "-ss", &seconds(at), "-i"])
                .arg(&self.path)
                .args([
                    "-map",
                    "0:v:0",
                    "-frames:v",
                    "1",
                    "-vf",
                    "scale=480:320:force_original_aspect_ratio=decrease",
                    "-c:v",
                    "mjpeg",
                    "-f",
                    "image2pipe",
                    "-",
                ]),
        )?;
        if output.stdout.is_empty() {
            return Err("该位置没有可预览的视频画面".into());
        }
        Ok(output.stdout)
    }

    pub fn waveform(&self) -> Result<Vec<f32>, String> {
        const BINS: usize = 2400;
        const RATE: u64 = 8000;
        let mut child = ffmpeg()
            .args(["-nostdin", "-v", "error", "-i"])
            .arg(&self.path)
            .args([
                "-map", "0:a:0", "-ac", "1", "-ar", "8000", "-f", "s16le", "-",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| err.to_string())?;
        let mut reader = BufReader::new(child.stdout.take().expect("piped stdout"));
        let mut peaks = vec![0.0f32; BINS];
        let mut position = 0u64;
        let total = (self.duration * RATE / 1000).max(1);
        let mut bytes = [0; 8192];
        let mut carry = None;
        loop {
            let size = reader.read(&mut bytes).map_err(|err| err.to_string())?;
            if size == 0 {
                break;
            }
            let mut input = bytes[..size].iter();
            if let Some(lo) = carry.take() {
                let hi = input.next().expect("nonempty read");
                let index = ((position * BINS as u64 / total) as usize).min(BINS - 1);
                peaks[index] =
                    peaks[index].max(i16::from_le_bytes([lo, *hi]).unsigned_abs() as f32 / 32768.);
                position += 1;
            }
            let mut pairs = input.as_slice().chunks_exact(2);
            for sample in &mut pairs {
                let index = ((position * BINS as u64 / total) as usize).min(BINS - 1);
                peaks[index] = peaks[index]
                    .max(i16::from_le_bytes([sample[0], sample[1]]).unsigned_abs() as f32 / 32768.);
                position += 1;
            }
            carry = pairs.remainder().first().copied();
        }
        if !child.wait().map_err(|err| err.to_string())?.success() {
            return Err("无法生成音频波形".into());
        }
        Ok(peaks)
    }

    pub fn preview(&self, span: Span, spans: &[Span]) -> Result<PreviewAudio, String> {
        let filter = preview_filter(span, spans)?;
        let mut feeder = self
            .clip_command(span, filter.path())
            .args(["-f", "wav", "-"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| err.to_string())?;
        let stream = feeder.stdout.take().expect("piped audio");
        let child = tool("ffplay")
            .args(["-v", "error", "-nodisp", "-autoexit", "-i", "pipe:0"])
            .stdin(Stdio::from(stream))
            .spawn();
        match child {
            Ok(child) => Ok(PreviewAudio {
                child,
                feeder,
                _filter: filter,
            }),
            Err(err) => {
                let _ = feeder.kill();
                let _ = feeder.wait();
                Err(err.to_string())
            }
        }
    }

    #[cfg(test)]
    fn write_preview(&self, span: Span, spans: &[Span], path: &Path) -> Result<(), String> {
        self.write_clip(
            Span {
                start: span.start.saturating_sub(600),
                end: (span.end + 600).min(self.duration),
            },
            spans,
            path,
        )
    }

    #[cfg(test)]
    fn write_clip(&self, span: Span, spans: &[Span], path: &Path) -> Result<(), String> {
        let filter = preview_filter(span, spans)?;
        checked(self.clip_command(span, filter.path()).arg(path))?;
        Ok(())
    }

    fn clip_command(&self, span: Span, filter: &Path) -> Command {
        let mut command = ffmpeg();
        command
            .args([
                "-nostdin",
                "-v",
                "error",
                "-y",
                "-ss",
                &seconds(span.start),
                "-i",
            ])
            .arg(&self.path)
            .args([
                "-map",
                "0:a:0",
                "-t",
                &seconds(span.end - span.start),
                "-/af",
            ])
            .arg(filter)
            .args(["-c:a", "pcm_s24le"]);
        command
    }
}

fn preview_filter(span: Span, spans: &[Span]) -> Result<tempfile::NamedTempFile, String> {
    let mut filter = tempfile::NamedTempFile::new().map_err(|err| err.to_string())?;
    filter
        .write_all(audio_filter(spans, span.start).as_bytes())
        .map_err(|err| err.to_string())?;
    Ok(filter)
}

pub(crate) struct PreviewAudio {
    pub child: Child,
    feeder: Child,
    _filter: tempfile::NamedTempFile,
}

impl Drop for PreviewAudio {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.feeder.kill();
        let _ = self.child.wait();
        let _ = self.feeder.wait();
    }
}

pub(crate) fn seconds(ms: u64) -> String {
    format!("{}.{:03}", ms / 1000, ms % 1000)
}

fn audio_filter(spans: &[Span], origin: u64) -> String {
    fn expression(spans: &[Span], time: &str) -> String {
        match spans {
            [] => "val(ch)".into(),
            [span] => format!(
                "if(gte({time},{}*s)*lt({time},{}*s),0,val(ch))",
                span.start, span.end
            ),
            _ => {
                let (left, right) = spans.split_at(spans.len() / 2);
                format!(
                    "if(lt({time},{}*s),{},{})",
                    right[0].start,
                    expression(left, time),
                    expression(right, time)
                )
            }
        }
    }
    if spans.is_empty() {
        return "anull".into();
    }
    // Round the local PTS to the sample grid before adding the preview origin.
    let time = format!("(round(t*s)*1000+{origin}*s)");
    format!("aeval=exprs='{}':c=same", expression(spans, &time))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyword_mute::{Edits, Span};

    fn decode(path: &Path, options: &[&str]) -> Vec<u8> {
        checked(
            Command::new("ffmpeg")
                .args(["-v", "error", "-i"])
                .arg(path)
                .args(options)
                .arg("-"),
        )
        .unwrap()
        .stdout
    }

    #[test]
    #[ignore = "requires ffmpeg and ffprobe on PATH"]
    fn synthetic_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.mov");
        checked(
            Command::new("ffmpeg")
                .args([
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=size=160x90:rate=25:duration=8",
                    "-f",
                    "lavfi",
                    "-i",
                    "aevalsrc=0.25+0.1*sin(2*PI*440*t)|0.2+0.1*cos(2*PI*330*t):s=48000:d=8",
                    "-c:v",
                    "mpeg4",
                    "-c:a",
                    "pcm_s16le",
                ])
                .arg(&source),
        )
        .unwrap();
        let media = Media::open(source.clone()).unwrap();
        let mute = dir.path().join("muted.mov");
        let undo = dir.path().join("undo.mov");
        let preview = dir.path().join("preview.wav");
        let review = dir.path().join("review.wav");
        let mut edits = Edits::default();
        edits.apply(
            [
                Span {
                    start: 1200,
                    end: 1800,
                },
                Span {
                    start: 3000,
                    end: 4200,
                },
            ]
            .into_iter(),
        );
        media
            .write_preview(
                Span {
                    start: 1200,
                    end: 1800,
                },
                &edits.applied,
                &preview,
            )
            .unwrap();
        media.export(&edits.applied, &mute).unwrap();
        let adjusted_word = Span {
            start: 2200,
            end: 2500,
        };
        media
            .write_clip(
                Span {
                    start: 1900,
                    end: 2600,
                },
                &edits.previewing(adjusted_word),
                &review,
            )
            .unwrap();
        assert_eq!(edits.applied.len(), 2);
        assert!(media.export(&edits.applied, &source).is_err());
        edits.undo();
        media.export(&edits.applied, &undo).unwrap();

        let video = ["-map", "0:v:0", "-f", "framemd5"];
        let frames = decode(&source, &video);
        assert_eq!(
            String::from_utf8_lossy(&frames)
                .lines()
                .filter(|l| !l.starts_with('#'))
                .count(),
            200
        );
        for file in [&mute, &undo] {
            assert_eq!(Media::open(file.to_path_buf()).unwrap().duration, 8000);
            assert!(
                decode(file, &video) == frames,
                "changed decoded video or frame timestamps"
            );
        }
        let pcm = ["-map", "0:a:0", "-f", "s16le"];
        let original = decode(&source, &pcm);
        assert!(
            decode(&undo, &pcm) == original,
            "undo changed original samples"
        );
        let muted = decode(&mute, &pcm);
        let review_audio = decode(&review, &pcm);
        let bytes_per_ms = 48 * 4;
        assert_eq!(
            &review_audio[..100 * bytes_per_ms],
            &original[1900 * bytes_per_ms..2000 * bytes_per_ms]
        );
        assert!(
            review_audio[100 * bytes_per_ms..600 * bytes_per_ms]
                .iter()
                .all(|&byte| byte == 0)
        );
        assert_eq!(
            &review_audio[600 * bytes_per_ms..],
            &original[2500 * bytes_per_ms..2600 * bytes_per_ms]
        );
        assert_eq!(
            &muted[2000 * bytes_per_ms..2500 * bytes_per_ms],
            &original[2000 * bytes_per_ms..2500 * bytes_per_ms]
        );
        assert_eq!(muted.len(), 48000 * 8 * 4);
        assert_eq!(muted.len(), original.len());
        for (n, (src, out)) in original
            .chunks_exact(4)
            .zip(muted.chunks_exact(4))
            .enumerate()
        {
            assert_ne!(src, &[0u8; 4]);
            let expected = if (57600..86400).contains(&n) || (144000..201600).contains(&n) {
                &[0u8; 4]
            } else {
                src
            };
            assert_eq!(out, expected, "unexpected stereo sample {n}");
        }
        assert!(
            decode(&preview, &pcm) == muted[28800 * 4..115200 * 4],
            "preview differs from exported audio"
        );
    }
}
