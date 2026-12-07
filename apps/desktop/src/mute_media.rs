use crate::keyword_mute::Span;
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::{Command, Output},
};

fn checked(command: &mut Command) -> Result<Output, String> {
    let result = command
        .output()
        .map_err(|e| format!("{:?}：{e}", command.get_program()))?;
    if result.status.success() {
        Ok(result)
    } else {
        Err(String::from_utf8_lossy(&result.stderr).trim().to_owned())
    }
}

#[derive(Clone)]
pub(crate) struct Media {
    pub path: PathBuf,
    pub duration: u64,
}

impl Media {
    pub fn open(path: PathBuf) -> Result<Self, String> {
        let data = checked(
            Command::new("ffprobe")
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
        for kind in ["video", "audio"] {
            let matching: Vec<_> = streams.iter().filter(|s| s["codec_type"] == kind).collect();
            if matching.len() != 1 {
                return Err("此版本需要一条视频流和一条音轨".into());
            }
            if matching[0]["start_time"]
                .as_str()
                .and_then(|v| v.parse::<f64>().ok())
                .is_some_and(|v| v.abs() > 0.000001)
            {
                return Err("此版本支持音视频从零时刻开始的素材".into());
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
        })
    }

    pub fn export(&self, spans: &[Span], destination: &Path) -> Result<(), String> {
        if destination.exists() {
            return Err("请选择新的文件名，已有文件会保留".into());
        }
        let parent = destination.parent().ok_or("导出目录无效")?;
        let tmp = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
        checked(
            Command::new("ffmpeg")
                .args(["-nostdin", "-v", "error", "-y", "-i"])
                .arg(&self.path)
                .args([
                    "-map",
                    "0:v:0",
                    "-map",
                    "0:a:0",
                    "-c:v",
                    "copy",
                    "-c:a",
                    "alac",
                    "-af",
                    &audio_filter(spans),
                    "-f",
                    "mov",
                ])
                .arg(tmp.path()),
        )?;
        tmp.persist_noclobber(destination)
            .map_err(|e| e.error.to_string())?;
        Ok(())
    }

    pub fn listen(&self, span: Span, spans: &[Span]) -> Result<(), String> {
        let clip = tempfile::Builder::new()
            .suffix(".wav")
            .tempfile()
            .map_err(|e| e.to_string())?;
        self.write_preview(span, spans, clip.path())?;
        checked(
            Command::new("ffplay")
                .args(["-v", "error", "-nodisp", "-autoexit"])
                .arg(clip.path()),
        )?;
        Ok(())
    }
    fn write_preview(&self, span: Span, spans: &[Span], path: &Path) -> Result<(), String> {
        let start = span.start.saturating_sub(600);
        let end = (span.end + 600).min(self.duration);
        let filter = format!(
            "{},atrim=start={}:end={},asetpts=PTS-STARTPTS",
            audio_filter(spans),
            seconds(start),
            seconds(end)
        );
        checked(
            Command::new("ffmpeg")
                .args(["-nostdin", "-y", "-v", "error", "-i"])
                .arg(&self.path)
                .args(["-map", "0:a:0", "-af", &filter, "-c:a", "pcm_s24le"])
                .arg(path),
        )?;
        Ok(())
    }
}

fn seconds(ms: u64) -> String {
    format!("{}.{:03}", ms / 1000, ms % 1000)
}

fn audio_filter(spans: &[Span]) -> String {
    if spans.is_empty() {
        return "anull".into();
    }
    let inside = spans
        .iter()
        // FFmpeg adds floating-point frame and sample times. Round to the
        // source sample grid before comparing with integer millisecond bounds.
        .map(|span| {
            format!(
                "gte(round(t*s)*1000,{}*s)*lt(round(t*s)*1000,{}*s)",
                span.start, span.end
            )
        })
        .collect::<Vec<_>>()
        .join("+");
    format!("aeval=exprs='if({inside},0,val(ch))':c=same")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyword_mute::{Edits, search};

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
        let hits = search("最低价", media.duration);
        let mut edits = Edits::default();
        edits.apply(hits.iter().filter(|h| h.checked).map(|h| h.span));
        media
            .write_preview(hits[0].span, &edits.applied, &preview)
            .unwrap();
        media.export(&edits.applied, &mute).unwrap();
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
