use crate::CodecFormat;
use base::message_proto::{message, video_frame, EncodedVideoFrame, Message};
#[cfg(feature = "hwcodec")]
use hbb_common::anyhow::anyhow;
use hbb_common::{bail, chrono, log, ResultType};
#[cfg(feature = "hwcodec")]
use hwcodec::mux::{MuxContext, Muxer};
use std::{
    fs::{File, OpenOptions},
    io,
    ops::{Deref, DerefMut},
    path::PathBuf,
    sync::mpsc::Sender,
    time::Instant,
};
use webm::mux::{self, Segment, Track, VideoTrack, Writer};

const MIN_SECS: u64 = 1;

// Replace characters that are invalid in Windows filename components so recordings remain portable.
// Control characters are also replaced because they can make filenames invalid
// on Windows or invisible and difficult to handle on Linux and macOS.
fn sanitize_filename_component(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect()
}

#[derive(Debug, Clone)]
pub struct RecorderContext {
    pub server: bool,
    pub id: String,
    pub dir: String,
    pub display_idx: usize,
    pub camera: bool,
    pub tx: Option<Sender<RecordState>>,
}

#[derive(Debug, Clone)]
pub struct RecorderContext2 {
    pub filename: String,
    pub width: usize,
    pub height: usize,
    pub format: CodecFormat,
}

impl RecorderContext2 {
    pub fn set_filename(&mut self, ctx: &RecorderContext) -> ResultType<()> {
        if !PathBuf::from(&ctx.dir).exists() {
            std::fs::create_dir_all(&ctx.dir)?;
        }
        let file = if ctx.server { "incoming" } else { "outgoing" }.to_string()
            + "_"
            + &sanitize_filename_component(&ctx.id)
            + &chrono::Local::now().format("_%Y%m%d%H%M%S%3f_").to_string()
            + &format!(
                "{}{}_",
                if ctx.camera { "camera" } else { "display" },
                ctx.display_idx
            )
            + &self.format.to_string().to_lowercase()
            + if self.format == CodecFormat::VP9
                || self.format == CodecFormat::VP8
                || self.format == CodecFormat::AV1
            {
                ".webm"
            } else {
                ".mp4"
            };
        self.filename = PathBuf::from(&ctx.dir)
            .join(file)
            .to_string_lossy()
            .to_string();
        Ok(())
    }
}

unsafe impl Send for Recorder {}
unsafe impl Sync for Recorder {}

pub trait RecorderApi {
    fn new(ctx: RecorderContext, ctx2: RecorderContext2) -> ResultType<Self>
    where
        Self: Sized;
    fn write_video(&mut self, frame: &EncodedVideoFrame) -> bool;
}

#[derive(Debug)]
pub enum RecordState {
    NewFile(String),
    NewFrame,
    WriteTail,
    RemoveFile,
}

pub struct Recorder {
    pub inner: Option<Box<dyn RecorderApi>>,
    ctx: RecorderContext,
    ctx2: Option<RecorderContext2>,
    pts: Option<i64>,
    check_failed: bool,
}

impl Deref for Recorder {
    type Target = Option<Box<dyn RecorderApi>>;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl DerefMut for Recorder {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}

impl Recorder {
    pub fn new(ctx: RecorderContext) -> ResultType<Self> {
        Ok(Self {
            inner: None,
            ctx,
            ctx2: None,
            pts: None,
            check_failed: false,
        })
    }

    fn check(&mut self, w: usize, h: usize, format: CodecFormat) -> ResultType<()> {
        match self.ctx2 {
            Some(ref ctx2) => {
                if ctx2.width != w || ctx2.height != h || ctx2.format != format {
                    let mut ctx2 = RecorderContext2 {
                        width: w,
                        height: h,
                        format,
                        filename: Default::default(),
                    };
                    ctx2.set_filename(&self.ctx)?;
                    self.ctx2 = Some(ctx2);
                    self.inner = None;
                }
            }
            None => {
                let mut ctx2 = RecorderContext2 {
                    width: w,
                    height: h,
                    format,
                    filename: Default::default(),
                };
                ctx2.set_filename(&self.ctx)?;
                self.ctx2 = Some(ctx2);
                self.inner = None;
            }
        }
        let Some(ctx2) = &self.ctx2 else {
            bail!("ctx2 is None");
        };
        if self.inner.is_none() {
            self.inner = match format {
                CodecFormat::VP8 | CodecFormat::VP9 | CodecFormat::AV1 => Some(Box::new(
                    WebmRecorder::new(self.ctx.clone(), (*ctx2).clone())?,
                )),
                #[cfg(feature = "hwcodec")]
                _ => Some(Box::new(HwRecorder::new(
                    self.ctx.clone(),
                    (*ctx2).clone(),
                )?)),
                #[cfg(not(feature = "hwcodec"))]
                _ => bail!("unsupported codec type"),
            };
            // pts is None when new inner is created
            self.pts = None;
            self.send_state(RecordState::NewFile(ctx2.filename.clone()));
        }
        Ok(())
    }

    pub fn write_message(&mut self, msg: &Message, w: usize, h: usize) {
        if let Some(message::Union::VideoFrame(vf)) = &msg.union {
            if let Some(frame) = &vf.union {
                self.write_frame(frame, w, h).ok();
            }
        }
    }

    pub fn write_frame(
        &mut self,
        frame: &video_frame::Union,
        w: usize,
        h: usize,
    ) -> ResultType<()> {
        if self.check_failed {
            bail!("check failed");
        }
        let format = CodecFormat::from(frame);
        if format == CodecFormat::Unknown {
            bail!("unsupported frame type");
        }
        let res = self.check(w, h, format);
        if res.is_err() {
            self.check_failed = true;
            log::error!("check failed: {:?}", res);
            res?;
        }
        match frame {
            video_frame::Union::Vp8s(vp8s) => {
                for f in vp8s.frames.iter() {
                    self.check_pts(f.pts, f.key, w, h, format)?;
                    self.as_mut().map(|x| x.write_video(f));
                }
            }
            video_frame::Union::Vp9s(vp9s) => {
                for f in vp9s.frames.iter() {
                    self.check_pts(f.pts, f.key, w, h, format)?;
                    self.as_mut().map(|x| x.write_video(f));
                }
            }
            video_frame::Union::Av1s(av1s) => {
                for f in av1s.frames.iter() {
                    self.check_pts(f.pts, f.key, w, h, format)?;
                    self.as_mut().map(|x| x.write_video(f));
                }
            }
            #[cfg(feature = "hwcodec")]
            video_frame::Union::H264s(h264s) => {
                for f in h264s.frames.iter() {
                    self.check_pts(f.pts, f.key, w, h, format)?;
                    self.as_mut().map(|x| x.write_video(f));
                }
            }
            #[cfg(feature = "hwcodec")]
            video_frame::Union::H265s(h265s) => {
                for f in h265s.frames.iter() {
                    self.check_pts(f.pts, f.key, w, h, format)?;
                    self.as_mut().map(|x| x.write_video(f));
                }
            }
            _ => bail!("unsupported frame type"),
        }
        self.send_state(RecordState::NewFrame);
        Ok(())
    }

    fn check_pts(
        &mut self,
        pts: i64,
        key: bool,
        w: usize,
        h: usize,
        format: CodecFormat,
    ) -> ResultType<()> {
        // https://stackoverflow.com/questions/76379101/how-to-create-one-playable-webm-file-from-two-different-video-tracks-with-same-c
        if self.pts.is_none() && !key {
            bail!("first frame is not key frame");
        }
        let old_pts = self.pts;
        self.pts = Some(pts);
        if old_pts.clone().unwrap_or_default() > pts {
            log::info!("pts {:?} -> {}, change record filename", old_pts, pts);
            self.inner = None;
            self.ctx2 = None;
            let res = self.check(w, h, format);
            if res.is_err() {
                self.check_failed = true;
                log::error!("check failed: {:?}", res);
                res?;
            }
            self.pts = Some(pts);
        }
        Ok(())
    }

    fn send_state(&self, state: RecordState) {
        self.ctx.tx.as_ref().map(|tx| tx.send(state));
    }
}

struct WebmRecorder {
    vt: VideoTrack,
    webm: Option<Segment<Writer<File>>>,
    ctx: RecorderContext,
    ctx2: RecorderContext2,
    key: bool,
    written: bool,
    start: Instant,
}

impl RecorderApi for WebmRecorder {
    fn new(ctx: RecorderContext, ctx2: RecorderContext2) -> ResultType<Self> {
        let out = match {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&ctx2.filename)
        } {
            Ok(file) => file,
            Err(ref e) if e.kind() == io::ErrorKind::AlreadyExists => File::create(&ctx2.filename)?,
            Err(e) => return Err(e.into()),
        };
        let mut webm = match mux::Segment::new(mux::Writer::new(out)) {
            Some(v) => v,
            None => bail!("Failed to create webm mux"),
        };
        let vt = webm.add_video_track(
            ctx2.width as _,
            ctx2.height as _,
            None,
            if ctx2.format == CodecFormat::VP9 {
                mux::VideoCodecId::VP9
            } else if ctx2.format == CodecFormat::VP8 {
                mux::VideoCodecId::VP8
            } else {
                mux::VideoCodecId::AV1
            },
        );
        if ctx2.format == CodecFormat::AV1 {
            // [129, 8, 12, 0] in 3.6.0, but zero works
            let codec_private = vec![0, 0, 0, 0];
            if !webm.set_codec_private(vt.track_number(), &codec_private) {
                bail!("Failed to set codec private");
            }
        }
        Ok(WebmRecorder {
            vt,
            webm: Some(webm),
            ctx,
            ctx2,
            key: false,
            written: false,
            start: Instant::now(),
        })
    }

    fn write_video(&mut self, frame: &EncodedVideoFrame) -> bool {
        if frame.key {
            self.key = true;
        }
        if self.key {
            let ok = self
                .vt
                .add_frame(&frame.data, frame.pts as u64 * 1_000_000, frame.key);
            if ok {
                self.written = true;
            }
            ok
        } else {
            false
        }
    }
}

impl Drop for WebmRecorder {
    fn drop(&mut self) {
        let _ = std::mem::replace(&mut self.webm, None).map_or(false, |webm| webm.finalize(None));
        let mut state = RecordState::WriteTail;
        if !self.written || self.start.elapsed().as_secs() < MIN_SECS {
            std::fs::remove_file(&self.ctx2.filename).ok();
            state = RecordState::RemoveFile;
        }
        self.ctx.tx.as_ref().map(|tx| tx.send(state));
    }
}

#[cfg(feature = "hwcodec")]
struct HwRecorder {
    muxer: Option<Muxer>,
    ctx: RecorderContext,
    ctx2: RecorderContext2,
    written: bool,
    key: bool,
    start: Instant,
}

#[cfg(feature = "hwcodec")]
impl RecorderApi for HwRecorder {
    fn new(ctx: RecorderContext, ctx2: RecorderContext2) -> ResultType<Self> {
        let muxer = Muxer::new(MuxContext {
            filename: ctx2.filename.clone(),
            width: ctx2.width,
            height: ctx2.height,
            is265: ctx2.format == CodecFormat::H265,
            framerate: crate::hwcodec::DEFAULT_FPS as _,
        })
        .map_err(|_| anyhow!("Failed to create hardware muxer"))?;
        Ok(HwRecorder {
            muxer: Some(muxer),
            ctx,
            ctx2,
            written: false,
            key: false,
            start: Instant::now(),
        })
    }

    fn write_video(&mut self, frame: &EncodedVideoFrame) -> bool {
        if frame.key {
            self.key = true;
        }
        if self.key {
            let ok = self
                .muxer
                .as_mut()
                .map(|m| m.write_video(&frame.data, frame.key).is_ok())
                .unwrap_or_default();
            if ok {
                self.written = true;
            }
            ok
        } else {
            false
        }
    }
}

#[cfg(feature = "hwcodec")]
impl Drop for HwRecorder {
    fn drop(&mut self) {
        self.muxer.as_mut().map(|m| m.write_tail().ok());
        let mut state = RecordState::WriteTail;
        if !self.written || self.start.elapsed().as_secs() < MIN_SECS {
            // The process cannot access the file because it is being used by another process
            self.muxer = None;
            std::fs::remove_file(&self.ctx2.filename).ok();
            state = RecordState::RemoveFile;
        }
        self.ctx.tx.as_ref().map(|tx| tx.send(state));
    }
}

/// Statistics returned by [`DirectStreamRecorder`] when finalizing a zero-re-encode stream recording.
#[derive(Debug, Clone, Default)]
pub struct DirectRecordStats {
    pub codec: String,
    pub container: String,
    pub width: usize,
    pub height: usize,
    pub frames_written: usize,
    pub keyframes_written: usize,
    pub video_payload_bytes: u64,
    pub last_pts_ms: u64,
}

enum DirectMuxBackend {
    Webm {
        vt: VideoTrack,
        webm: Option<Segment<Writer<File>>>,
    },
    #[cfg(feature = "hwcodec")]
    Mp4 {
        muxer: Option<Muxer>,
    },
}

/// Zero-decode, zero-re-encode direct stream recorder for headless CLI screen recording.
///
/// Writes already-compressed inter-frame delta packets (`VP8` / `VP9` / `AV1` -> `.webm`,
/// `H264` / `H265` -> `.mp4`) directly to the caller's target file path, rebasing PTS relative
/// to the first keyframe so recordings always begin at `00:00.000` and preserve exact duration
/// even when VFR static-screen suppression transmits zero frames during idle periods.
pub struct DirectStreamRecorder {
    output_path: PathBuf,
    backend: Option<DirectMuxBackend>,
    format: Option<CodecFormat>,
    base_pts_ms: Option<i64>,
    base_instant: Option<Instant>,
    last_rel_pts_ms: u64,
    stats: DirectRecordStats,
    finalized: bool,
}

impl DirectStreamRecorder {
    pub fn new(output_path: PathBuf) -> Self {
        Self {
            output_path,
            backend: None,
            format: None,
            base_pts_ms: None,
            base_instant: None,
            last_rel_pts_ms: 0,
            stats: DirectRecordStats::default(),
            finalized: false,
        }
    }

    pub fn stats(&self) -> &DirectRecordStats {
        &self.stats
    }

    pub fn has_keyframe(&self) -> bool {
        self.stats.keyframes_written > 0
    }

    fn init_backend(&mut self, w: usize, h: usize, format: CodecFormat) -> ResultType<()> {
        if let Some(parent) = self.output_path.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let filename_str = self.output_path.to_string_lossy().into_owned();
        let (backend, container) = match format {
            CodecFormat::VP8 | CodecFormat::VP9 | CodecFormat::AV1 => {
                let out = File::create(&self.output_path)?;
                let mut webm = match mux::Segment::new(mux::Writer::new(out)) {
                    Some(v) => v,
                    None => bail!("Failed to create WebM muxer for {}", filename_str),
                };
                let codec_id = if format == CodecFormat::VP9 {
                    mux::VideoCodecId::VP9
                } else if format == CodecFormat::VP8 {
                    mux::VideoCodecId::VP8
                } else {
                    mux::VideoCodecId::AV1
                };
                let vt = webm.add_video_track(w as _, h as _, None, codec_id);
                if format == CodecFormat::AV1 {
                    let codec_private = vec![0, 0, 0, 0];
                    if !webm.set_codec_private(vt.track_number(), &codec_private) {
                        bail!("Failed to set AV1 codec private header");
                    }
                }
                (
                    DirectMuxBackend::Webm {
                        vt,
                        webm: Some(webm),
                    },
                    "webm",
                )
            }
            #[cfg(feature = "hwcodec")]
            CodecFormat::H264 | CodecFormat::H265 => {
                let muxer = Muxer::new(MuxContext {
                    filename: filename_str,
                    width: w,
                    height: h,
                    is265: format == CodecFormat::H265,
                    framerate: crate::hwcodec::DEFAULT_FPS as _,
                })
                .map_err(|_| anyhow!("Failed to create MP4 hardware muxer"))?;
                (
                    DirectMuxBackend::Mp4 { muxer: Some(muxer) },
                    "mp4",
                )
            }
            _ => bail!("Unsupported video codec for direct recording: {:?}", format),
        };
        self.backend = Some(backend);
        self.format = Some(format);
        self.stats.codec = format.to_string();
        self.stats.container = container.to_owned();
        self.stats.width = w;
        self.stats.height = h;
        Ok(())
    }

    fn write_encoded_packet(
        &mut self,
        f: &EncodedVideoFrame,
        w: usize,
        h: usize,
        format: CodecFormat,
    ) -> ResultType<bool> {
        if self.backend.is_none() {
            if !f.key {
                // Must start stream recording on a keyframe
                return Ok(false);
            }
            self.init_backend(w, h, format)?;
            self.base_pts_ms = Some(f.pts);
            self.base_instant = Some(Instant::now());
            self.last_rel_pts_ms = 0;
        } else if self.format != Some(format) || self.stats.width != w || self.stats.height != h {
            bail!(
                "Stream codec/resolution changed mid-recording ({:?} {}x{} -> {:?} {}x{})",
                self.format,
                self.stats.width,
                self.stats.height,
                format,
                w,
                h
            );
        }

        let rel_pts_ms = if self.stats.frames_written == 0 {
            0
        } else {
            let from_pts = self
                .base_pts_ms
                .map(|base| f.pts.saturating_sub(base))
                .unwrap_or(0);
            let candidate = if from_pts > 0 {
                from_pts as u64
            } else {
                self.base_instant
                    .map(|t| t.elapsed().as_millis() as u64)
                    .unwrap_or(self.last_rel_pts_ms + 1)
            };
            if candidate <= self.last_rel_pts_ms {
                self.last_rel_pts_ms + 1
            } else {
                candidate
            }
        };

        let wrote = match self.backend.as_mut() {
            Some(DirectMuxBackend::Webm { vt, .. }) => {
                vt.add_frame(&f.data, rel_pts_ms * 1_000_000, f.key)
            }
            #[cfg(feature = "hwcodec")]
            Some(DirectMuxBackend::Mp4 { muxer }) => muxer
                .as_mut()
                .map(|m| m.write_video(&f.data, f.key).is_ok())
                .unwrap_or(false),
            None => false,
        };

        if wrote {
            self.last_rel_pts_ms = rel_pts_ms;
            self.stats.last_pts_ms = rel_pts_ms;
            self.stats.frames_written += 1;
            if f.key {
                self.stats.keyframes_written += 1;
            }
            self.stats.video_payload_bytes = self
                .stats
                .video_payload_bytes
                .saturating_add(f.data.len() as u64);
        }
        Ok(wrote)
    }

    pub fn write_video_frame(
        &mut self,
        frame: &video_frame::Union,
        w: usize,
        h: usize,
    ) -> ResultType<usize> {
        let format = CodecFormat::from(frame);
        if format == CodecFormat::Unknown {
            bail!("Unknown video frame codec");
        }
        let mut count = 0usize;
        match frame {
            video_frame::Union::Vp8s(vp8s) => {
                for f in vp8s.frames.iter() {
                    if self.write_encoded_packet(f, w, h, format)? {
                        count += 1;
                    }
                }
            }
            video_frame::Union::Vp9s(vp9s) => {
                for f in vp9s.frames.iter() {
                    if self.write_encoded_packet(f, w, h, format)? {
                        count += 1;
                    }
                }
            }
            video_frame::Union::Av1s(av1s) => {
                for f in av1s.frames.iter() {
                    if self.write_encoded_packet(f, w, h, format)? {
                        count += 1;
                    }
                }
            }
            #[cfg(feature = "hwcodec")]
            video_frame::Union::H264s(h264s) => {
                for f in h264s.frames.iter() {
                    if self.write_encoded_packet(f, w, h, format)? {
                        count += 1;
                    }
                }
            }
            #[cfg(feature = "hwcodec")]
            video_frame::Union::H265s(h265s) => {
                for f in h265s.frames.iter() {
                    if self.write_encoded_packet(f, w, h, format)? {
                        count += 1;
                    }
                }
            }
            _ => bail!("Unsupported frame union variant for direct recording"),
        }
        Ok(count)
    }

    pub fn finalize(&mut self, target_duration_ms: Option<u64>) -> ResultType<DirectRecordStats> {
        if self.finalized {
            return Ok(self.stats.clone());
        }
        self.finalized = true;
        match self.backend.take() {
            Some(DirectMuxBackend::Webm { mut webm, .. }) => {
                if let Some(seg) = webm.take() {
                    let dur = target_duration_ms
                        .map(|d| d.max(self.last_rel_pts_ms.saturating_add(33)))
                        .or_else(|| Some(self.last_rel_pts_ms.saturating_add(33)));
                    if !seg.finalize(dur) {
                        bail!("Failed to finalize WebM segment");
                    }
                }
            }
            #[cfg(feature = "hwcodec")]
            Some(DirectMuxBackend::Mp4 { mut muxer }) => {
                if let Some(mut m) = muxer.take() {
                    m.write_tail()
                        .map_err(|_| anyhow!("Failed to finalize MP4 trailer"))?;
                }
            }
            None => bail!("No video keyframe was received during the recording window"),
        }
        Ok(self.stats.clone())
    }
}

impl Drop for DirectStreamRecorder {
    fn drop(&mut self) {
        if !self.finalized && self.backend.is_some() {
            let _ = self.finalize(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::sanitize_filename_component;

    #[test]
    fn sanitize_recording_filename_component() {
        assert_eq!(
            sanitize_filename_component("192.168.1.2:21118"),
            "192.168.1.2_21118"
        );
        assert_eq!(
            sanitize_filename_component("[2001:db8::1]:21118"),
            "[2001_db8__1]_21118"
        );
        assert_eq!(
            sanitize_filename_component("peer/name\\with?bad\nchars"),
            "peer_name_with_bad_chars"
        );
    }
}
