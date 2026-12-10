//! FFmpeg とのパイプでコマを渡し、音声は入力ファイルからコピーする。

use std::io::{BufReader, BufWriter, Read, Write};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};

use serde_json::Value;

use super::{composite, frame_bytes, make_frame, Layer, Renderer};
use crate::pipeline;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

struct Video {
    index: u64,
    w: u32,
    h: u32,
    fps: (u32, u32),
    sar: (u32, u32),
}

fn ratio(value: &Value, delimiter: char) -> Option<(u32, u32)> {
    let (n, d) = value.as_str()?.split_once(delimiter)?;
    let (n, d) = (n.parse().ok()?, d.parse().ok()?);
    (n > 0 && d > 0).then_some((n, d))
}

impl Video {
    fn from_probe(data: &Value) -> Result<Self, String> {
        let video = data["streams"].get(0).ok_or("入力に映像がありません")?;
        let index = video["index"].as_u64().ok_or("映像トラックの番号を取得できません")?;
        let dimension = |key: &str| video[key].as_u64().and_then(|n| u32::try_from(n).ok());
        let (mut w, mut h) = dimension("width").zip(dimension("height")).ok_or("映像の大きさを取得できません")?;
        let fps = ratio(&video["avg_frame_rate"], '/')
            .or_else(|| ratio(&video["r_frame_rate"], '/'))
            .ok_or("映像のフレームレートを取得できません")?;
        let mut sar = ratio(&video["sample_aspect_ratio"], ':').unwrap_or((1, 1));
        let rotation = video["side_data_list"].as_array().into_iter().flatten().find_map(|v| v["rotation"].as_f64());
        if rotation.is_some_and(|r| (r.abs() % 180.0 - 90.0).abs() < 1.0) {
            std::mem::swap(&mut w, &mut h);
            sar = (sar.1, sar.0);
        }
        frame_bytes(w, h)?;
        Ok(Self { index, w, h, fps, sar })
    }

    fn probe(input: &Path) -> Result<Self, String> {
        let output = Command::new("ffprobe")
            .creation_flags(CREATE_NO_WINDOW)
            .args([
                "-v",
                "error",
                "-select_streams",
                "V:0",
                "-show_entries",
                "stream=index,width,height,avg_frame_rate,r_frame_rate,sample_aspect_ratio:stream_side_data=rotation",
                "-of",
                "json",
                "-i",
            ])
            .arg(input)
            .output()
            .map_err(|e| format!("ffprobe を起動できません。FFmpeg を PATH に追加してください: {e}"))?;
        if !output.status.success() {
            return Err(format!("ffprobe: {}", String::from_utf8_lossy(&output.stderr).trim()));
        }
        let data = serde_json::from_slice(&output.stdout).map_err(|e| format!("ffprobe の応答: {e}"))?;
        Self::from_probe(&data)
    }

    fn fps_string(&self) -> String {
        format!("{}/{}", self.fps.0, self.fps.1)
    }
}

struct Ffmpeg(Child);

impl Ffmpeg {
    fn start(command: &mut Command) -> Result<Self, String> {
        command
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map(Self)
            .map_err(|e| format!("ffmpeg を起動できません。FFmpeg を PATH に追加してください: {e}"))
    }

    fn finish(&mut self, operation: &str) -> Result<(), String> {
        let status = self.0.wait().map_err(|e| format!("ffmpeg {operation}: {e}"))?;
        if !status.success() {
            return Err(format!("ffmpeg {operation}: {status}"));
        }
        Ok(())
    }
}

impl Drop for Ffmpeg {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

pub(super) fn render(input: &Path, output: &Path, read_every: u32, renderer: &mut Renderer) -> Result<(), String> {
    let input = std::path::absolute(input).map_err(|e| e.to_string())?;
    let video = Video::probe(&input)?;
    let mut decode = Ffmpeg::start(
        Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-xerror", "-i"])
            .arg(&input)
            .args(["-map", &format!("0:{}", video.index), "-vf", &format!("fps={}:start_time=0", video.fps_string())])
            .args([
                "-fps_mode",
                "passthrough",
                "-pix_fmt",
                "bgra",
                "-c:v",
                "rawvideo",
                "-threads:v",
                "1",
                "-f",
                "rawvideo",
                "pipe:1",
            ])
            .stdout(Stdio::piped()),
    )?;
    let mut encode = Ffmpeg::start(
        Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-nostdin",
                "-y",
                "-xerror",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "bgra",
            ])
            .args([
                "-video_size",
                &format!("{}x{}", video.w, video.h),
                "-framerate",
                &video.fps_string(),
                "-i",
                "pipe:0",
                "-i",
            ])
            .arg(&input)
            .args(["-map", "0:v:0", "-map", "1:a?", "-c:a", "copy"])
            .args(["-vf", &format!("pad=ceil(iw/2)*2:ceil(ih/2)*2,setsar={}/{}", video.sar.0, video.sar.1)])
            .args([
                "-c:v",
                "libx264",
                "-preset",
                "fast",
                "-crf",
                "18",
                "-pix_fmt",
                "yuv420p",
                "-movflags",
                "+faststart",
                "-f",
                "mp4",
            ])
            .arg(output)
            .stdin(Stdio::piped())
            .stdout(Stdio::null()),
    )?;
    let mut reader = BufReader::new(decode.0.stdout.take().ok_or("ffmpeg の映像出力を開けません")?);
    let mut writer = BufWriter::new(encode.0.stdin.take().ok_or("ffmpeg の映像入力を開けません")?);
    let bytes = frame_bytes(video.w, video.h)?;
    let mut source = make_frame(video.w, video.h, vec![0; bytes])?;
    let mut previous = vec![0; bytes];
    let mut result = make_frame(video.w, video.h, vec![0; bytes])?;
    let mut layers: Vec<Layer> = Vec::new();
    let mut sample = Vec::new();
    let (mut frames, mut reads) = (0u64, 0u64);
    let mut next_read = 0u64;
    let step = (u64::from(read_every) * u64::from(video.fps.0)).div_ceil(1000 * u64::from(video.fps.1));
    let mut needs_read = true;
    while read_frame(&mut reader, &mut source.bgra).map_err(|e| format!("映像の読み込み: {e}"))? {
        let changed = source.bgra != previous;
        needs_read |= changed;
        let read = needs_read && frames >= next_read;
        if read {
            layers = renderer.read(&source)?;
            reads += 1;
            next_read = frames.saturating_add(step);
            needs_read = false;
        } else if changed {
            // 読み直す間隔を空けたときも、古い字や地を次のコマに重ねない。
            for l in &mut layers {
                let img = &l.image;
                l.visible = source.crop_into(img.region, &mut sample)
                    && (sample == img.pixels
                        || pipeline::changed_since_paint(l.core, img.region, &img.pixels, &img.ink, &sample)
                            == Some((false, false)));
            }
        }
        if read || changed {
            result.bgra.copy_from_slice(&source.bgra);
            composite(&mut result, &layers);
        }
        writer.write_all(&result.bgra).map_err(|e| format!("映像の書き出し: {e}"))?;
        std::mem::swap(&mut source.bgra, &mut previous);
        frames += 1;
        if frames.is_multiple_of(300) {
            eprintln!("{frames} コマ処理済み");
        }
    }
    decode.finish("読み込み")?;
    if frames == 0 {
        return Err("入力にコマがありません".into());
    }
    writer.flush().map_err(|e| format!("映像の書き出し: {e}"))?;
    drop(writer);
    encode.finish("書き出し")?;
    eprintln!("{frames} コマを書き出し（読み取り {reads} 回）");
    Ok(())
}

fn read_frame(reader: &mut impl Read, frame: &mut [u8]) -> std::io::Result<bool> {
    loop {
        match reader.read(&mut frame[..1]) {
            Ok(0) => return Ok(false),
            Ok(_) => return reader.read_exact(&mut frame[1..]).map(|_| true),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_handles_rotation_and_exact_rate() {
        let data = serde_json::json!({"streams": [{
            "index": 1, "width": 1920, "height": 1080,
            "avg_frame_rate": "30000/1001", "r_frame_rate": "30/1",
            "sample_aspect_ratio": "4:3", "side_data_list": [{"rotation": -90}]
        }]});
        let video = Video::from_probe(&data).unwrap();
        assert_eq!((video.index, video.w, video.h, video.sar), (1, 1080, 1920, (3, 4)));
        assert_eq!(video.fps_string(), "30000/1001");
        assert!(Video::from_probe(&serde_json::json!({"streams": []})).is_err());
    }

    #[test]
    fn truncated_frames_are_distinct_from_clean_eof() {
        let mut frame = [0; 4];
        let mut input: &[u8] = &[10, 20, 30, 40];
        assert!(read_frame(&mut input, &mut frame).unwrap());
        assert_eq!(frame, [10, 20, 30, 40]);
        assert!(!read_frame(&mut input, &mut frame).unwrap());
        assert_eq!(read_frame(&mut &b"xyz"[..], &mut frame).unwrap_err().kind(), std::io::ErrorKind::UnexpectedEof);
    }
}
