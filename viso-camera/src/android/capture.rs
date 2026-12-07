//! A camera's capture: Camera2 opened at once to show its first picture,
//! then closed unless it plays; the user's leave asked through the
//! activity where the app has none, which the APK declares
//! (`android.permission.CAMERA`). While it plays and a tap listens, each
//! picture is lent to the taps as the loop takes it, whether a view shows
//! it or not.

use std::ffi::CStr;
use std::ptr;
use std::sync::mpsc::{self, Receiver, Sender};

use jni_sys::{JNI_OK, JNIEnv, jint, jobject, jvalue};
use viso_media::{
    CameraFacing, CameraInfo, CameraRequest, Frame, ImageReader, LiveSource, VideoError,
    VideoEvent, VideoInfo,
};

use super::{
    Java, Report, buffer, call, clear, current_activity, env, java, new_string, take_exception,
};
use crate::mode::{self as camera, CameraMode};
use crate::tap;

/// It could not go on: why.
const ERROR: jint = 2;
/// The display turned: its rotation in degrees.
const ROTATION: jint = 6;

/// Why a camera could not go on, as the Java side tells.
const DENIED: jint = 1;
const BUSY: jint = 2;
const GONE: jint = 3;

/// A camera as the Java side lists it, and the clockwise degrees its sensor
/// lies turned in the device.
struct Listed {
    info: CameraInfo,
    sensor: u32,
}

/// The cameras the Java side lists.
///
/// # Safety
///
/// `env` is the calling thread's environment, inside a local frame.
unsafe fn list(env: *mut JNIEnv, java: &Java) -> Vec<Listed> {
    // SAFETY: the caller's contract; a call of the static `list`, its array
    // of strings read element by element.
    let entries: Vec<String> = unsafe {
        let array = env_call!(
            env,
            CallStaticObjectMethodA,
            java.class,
            java.list,
            [jvalue { l: java.context }].as_ptr()
        );
        if !clear(env) || array.is_null() {
            return Vec::new();
        }
        (0..env_call!(env, GetArrayLength, array))
            .filter_map(|i| {
                let entry = env_call!(env, GetObjectArrayElement, array, i);
                if entry.is_null() {
                    return None;
                }
                let chars = env_call!(env, GetStringUTFChars, entry, ptr::null_mut());
                let text = (!chars.is_null()).then(|| {
                    let text = CStr::from_ptr(chars).to_string_lossy().into_owned();
                    env_call!(env, ReleaseStringUTFChars, entry, chars);
                    text
                });
                env_call!(env, DeleteLocalRef, entry);
                text
            })
            .collect()
    };
    let mut listed: Vec<Listed> = Vec::new();
    for entry in entries {
        let Some((head, id)) = entry.split_once(':') else {
            continue;
        };
        let (facing, side) = match head.as_bytes().first() {
            Some(b'F') => (CameraFacing::Front, "Front"),
            Some(b'B') => (CameraFacing::Back, "Back"),
            _ => (CameraFacing::External, "External"),
        };
        let sensor = head[1..].parse().unwrap_or(0);
        let before = listed.iter().filter(|l| l.info.facing == facing).count();
        let name = if before == 0 {
            format!("{side} camera")
        } else {
            format!("{side} camera {}", before + 1)
        };
        listed.push(Listed {
            info: CameraInfo {
                id: id.to_owned(),
                name,
                facing,
            },
            sensor,
        });
    }
    listed
}

/// The cameras the Java side lists.
pub(crate) fn cameras() -> Vec<CameraInfo> {
    let Some(java) = java() else {
        return Vec::new();
    };
    let Some(env) = env(java) else {
        return Vec::new();
    };
    // SAFETY: this thread's environment, inside a local frame popped after.
    unsafe {
        if env_call!(env, PushLocalFrame, 16) != JNI_OK {
            return Vec::new();
        }
        let listed = list(env, java);
        env_call!(env, PopLocalFrame, ptr::null_mut());
        listed.into_iter().map(|l| l.info).collect()
    }
}

/// The ways camera `id` captures, as the Java side tells.
///
/// # Safety
///
/// `env` is the calling thread's environment, inside a local frame.
unsafe fn modes(env: *mut JNIEnv, java: &Java, id: &str) -> Vec<CameraMode> {
    // SAFETY: the caller's contract; a call of the static `modes`, its int
    // array copied out.
    unsafe {
        let args = [
            jvalue { l: java.context },
            jvalue {
                l: new_string(env, id),
            },
        ];
        let array = env_call!(
            env,
            CallStaticObjectMethodA,
            java.class,
            java.modes,
            args.as_ptr()
        );
        if !clear(env) || array.is_null() {
            return Vec::new();
        }
        let length = env_call!(env, GetArrayLength, array).max(0) as usize;
        let mut ints = vec![0 as jint; length];
        env_call!(
            env,
            GetIntArrayRegion,
            array,
            0,
            length as jint,
            ints.as_mut_ptr()
        );
        if !clear(env) {
            return Vec::new();
        }
        let (modes, _) = ints.as_chunks::<3>();
        modes
            .iter()
            .filter(|&&[w, h, rate]| w > 0 && h > 0 && rate > 0)
            .map(|&[w, h, rate]| CameraMode {
                width: w as u32,
                height: h as u32,
                frame_rate: f64::from(rate),
            })
            .collect()
    }
}

/// A camera capturing into a reader of its mode's size.
pub(crate) struct Capture {
    java: &'static Java,
    /// The `VisoCamera`, a global reference.
    camera: jobject,
    reports: Receiver<Report>,
    /// The sender the Java side posts to, freed once it is closed.
    mailbox: *mut Sender<Report>,
    images: ImageReader,
    facing: CameraFacing,
    /// The clockwise degrees the sensor lies turned in the device, and the
    /// display's rotation.
    sensor: u32,
    display: u32,
    frame_rate: f32,
    ready: bool,
    /// Whether the picture taken last is not handed out yet.
    fresh: bool,
    failed: bool,
    wants_play: bool,
    /// Whether the Java side was asked to capture and not to stop since.
    capturing: bool,
    /// Where a picture is gathered upright for the taps.
    gathered: (Vec<u8>, Vec<u8>),
}

impl Capture {
    pub(crate) fn open(request: &CameraRequest) -> Result<Capture, VideoError> {
        let java = java().ok_or(VideoError::Unsupported)?;
        let env = env(java).ok_or(VideoError::WrongThread)?;
        let (tell, reports) = mpsc::channel();
        let mailbox = Box::into_raw(Box::new(tell));
        let mut images = ImageReader::new();
        // SAFETY: JNI calls on this thread's environment, inside a local
        // frame popped before returning; the constructor is called with the
        // types its descriptor names.
        let opened = unsafe {
            if env_call!(env, PushLocalFrame, 32) != JNI_OK {
                drop(Box::from_raw(mailbox));
                return Err(VideoError::Open("out of JNI references".to_owned()));
            }
            let opened = open_in(env, java, request, mailbox, &mut images);
            env_call!(env, PopLocalFrame, ptr::null_mut());
            opened
        };
        let (camera, facing, sensor, frame_rate) = match opened {
            Ok(opened) => opened,
            Err(error) => {
                // No report is made of a camera that never opened.
                // SAFETY: the mailbox nothing posts to, freed once.
                unsafe { drop(Box::from_raw(mailbox)) };
                return Err(error);
            }
        };
        let mut capture = Capture {
            java,
            camera,
            reports,
            mailbox,
            images,
            facing,
            sensor,
            display: 0,
            frame_rate,
            ready: false,
            fresh: false,
            failed: false,
            wants_play: false,
            capturing: false,
            gathered: (Vec::new(), Vec::new()),
        };
        capture.start();
        Ok(capture)
    }

    /// Asks the Java side to capture, with the user's leave.
    fn start(&mut self) {
        if self.capturing {
            return;
        }
        self.capturing = true;
        let Some(env) = env(self.java) else {
            return;
        };
        // SAFETY: this thread's environment; the local reference to the
        // activity live now (null without one, which the Java side takes) is
        // deleted once the call returns, the Java side holding its own.
        unsafe {
            let activity = current_activity(env);
            call(
                self.java,
                self.camera,
                self.java.start,
                &[jvalue { l: activity }],
            );
            if !activity.is_null() {
                env_call!(env, DeleteLocalRef, activity);
            }
        }
    }

    /// Asks the Java side to let the camera go.
    fn stop(&mut self) {
        if std::mem::take(&mut self.capturing) {
            call(self.java, self.camera, self.java.stop, &[]);
        }
    }

    /// Takes the newest picture drawn, if one came since, and lends it to
    /// the taps while the camera plays. Whether one came.
    fn take(&mut self) -> bool {
        if !self.images.take(Default::default(), self.turns()) {
            return false;
        }
        if self.wants_play && tap::tapping() {
            buffer::hand(&self.images, self.facing, &mut self.gathered);
        }
        true
    }

    /// The quarter turns clockwise that show a picture upright now: the
    /// sensor's, less the display's for a camera facing away, plus it for
    /// one facing the user, whose turning the sensor sees mirrored.
    fn turns(&self) -> u8 {
        let degrees = match self.facing {
            CameraFacing::Front => self.sensor + self.display,
            _ => self.sensor + 360 - self.display % 360,
        };
        ((degrees / 90) % 4) as u8
    }
}

impl LiveSource for Capture {
    fn poll(&mut self) -> Option<VideoEvent> {
        while !self.failed {
            let Ok(report) = self.reports.try_recv() else {
                break;
            };
            match report.kind {
                ERROR => {
                    self.failed = true;
                    self.capturing = false;
                    let why = match report.a {
                        DENIED => return Some(VideoEvent::Failed(VideoError::Denied)),
                        BUSY => "the camera is in use",
                        GONE => "the camera went away",
                        _ => "the camera failed",
                    };
                    return Some(VideoEvent::Failed(if self.ready {
                        VideoError::Play(why.to_owned())
                    } else {
                        VideoError::Open(why.to_owned())
                    }));
                }
                ROTATION => self.display = report.a.max(0) as u32 % 360,
                _ => {}
            }
        }
        if self.failed {
            return None;
        }
        if self.ready {
            // Pictures no view takes reach the taps still.
            if self.wants_play && tap::tapping() && self.take() {
                self.fresh = true;
            }
            return None;
        }
        if !self.take() {
            return None;
        }
        self.ready = true;
        self.fresh = true;
        if !self.wants_play {
            // Opened only to show its first picture.
            self.stop();
        }
        let frame = self.images.shown()?;
        Some(VideoEvent::Ready(VideoInfo {
            width: frame.width,
            height: frame.height,
            duration: None,
            frame_rate: Some(self.frame_rate),
            audio: false,
            seekable: false,
            facing: Some(self.facing),
        }))
    }

    fn frame(&mut self) -> Option<Frame<'_>> {
        if !self.ready {
            return None;
        }
        if !std::mem::take(&mut self.fresh) && !self.take() {
            return None;
        }
        self.images.shown()
    }

    fn play(&mut self) {
        self.wants_play = true;
        if !self.failed {
            self.start();
        }
    }

    fn pause(&mut self) {
        self.wants_play = false;
        if self.ready {
            self.stop();
        }
    }

    fn is_playing(&self) -> bool {
        self.wants_play && !self.failed
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        // Closing lets the camera go, after which nothing reports to the
        // mailbox; the reader's producer is gone once its session closes.
        call(self.java, self.camera, self.java.close, &[]);
        if let Some(env) = env(self.java) {
            // SAFETY: the camera's global reference, deleted once.
            unsafe { env_call!(env, DeleteGlobalRef, self.camera) };
        }
        // SAFETY: the mailbox the Java side no longer reports to, freed
        // once; the images go after.
        unsafe { drop(Box::from_raw(self.mailbox)) };
    }
}

/// Picks the camera and mode `request` names, makes `images` read its
/// mode's size and the Java camera capture into it; the camera as a global
/// reference, which way it faces, its sensor's turn and its rate.
///
/// # Safety
///
/// `env` is the calling thread's environment, inside a local frame; the
/// mailbox outlives the Java camera's reports.
unsafe fn open_in(
    env: *mut JNIEnv,
    java: &Java,
    request: &CameraRequest,
    mailbox: *mut Sender<Report>,
    images: &mut ImageReader,
) -> Result<(jobject, CameraFacing, u32, f32), VideoError> {
    // SAFETY: the caller's contract.
    unsafe {
        let listed = list(env, java);
        let infos: Vec<CameraInfo> = listed.iter().map(|l| l.info.clone()).collect();
        let info = camera::chosen(&infos, &request.camera)
            .ok_or_else(|| VideoError::Open("no such camera".to_owned()))?;
        let sensor = listed
            .iter()
            .find(|l| l.info == *info)
            .map_or(0, |l| l.sensor);
        let modes = modes(env, java, &info.id);
        let mode = camera::nearest_mode(&modes, request)
            .map(|i| modes[i])
            .ok_or_else(|| VideoError::Open("the camera has no mode".to_owned()))?;
        let id = new_string(env, &info.id);
        let mut made: Result<jobject, VideoError> =
            Err(VideoError::Open("no image reader".to_owned()));
        images.read_into(
            env.cast(),
            mode.width as jint,
            mode.height as jint,
            |surface| {
                let surface: jobject = surface.cast();
                let args = [
                    jvalue {
                        j: mailbox as jni_sys::jlong,
                    },
                    jvalue { l: java.context },
                    jvalue { l: id },
                    jvalue { l: surface },
                    jvalue {
                        i: mode.frame_rate.round() as jint,
                    },
                ];
                let local = env_call!(env, NewObjectA, java.class, java.new, args.as_ptr());
                made = if env_call!(env, ExceptionCheck) || local.is_null() {
                    Err(VideoError::Open(take_exception(env)))
                } else {
                    Ok(env_call!(env, NewGlobalRef, local))
                };
            },
        );
        Ok((made?, info.facing, sensor, mode.frame_rate as f32))
    }
}

/// Opens the camera `request` chooses.
pub(crate) fn open(request: &CameraRequest) -> Result<Box<dyn LiveSource>, VideoError> {
    Ok(Box::new(Capture::open(request)?))
}
