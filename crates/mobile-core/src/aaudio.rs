//! Android API 26+ output. The audio worker owns the stream for its entire
//! lifetime. Only the two callbacks borrow CallbackState across the FFI.
use crate::pcm_ring::PcmRing;
use anyhow::{ensure, Result};
use paneferry_audio::RATE;
use serde_json::{json, Value};
use std::{
    ffi::{c_char, c_void},
    panic::catch_unwind,
    ptr, slice,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use tokio::sync::Notify;

type Builder = *mut c_void;
type Stream = *mut c_void;
type DataCallback = unsafe extern "C" fn(Stream, *mut c_void, *mut c_void, i32) -> i32;
type ErrorCallback = unsafe extern "C" fn(Stream, *mut c_void, i32);

const AAUDIO_DIRECTION_OUTPUT: i32 = 0;
const AAUDIO_FORMAT_PCM_I16: i32 = 1;
const AAUDIO_SHARING_MODE_SHARED: i32 = 1;
const AAUDIO_PERFORMANCE_MODE_LOW_LATENCY: i32 = 12;
const AAUDIO_USAGE_GAME: i32 = 14;
const AAUDIO_CONTENT_TYPE_MUSIC: i32 = 2;
const AAUDIO_CALLBACK_RESULT_CONTINUE: i32 = 0;

#[link(name = "aaudio")]
unsafe extern "C" {
    fn AAudio_createStreamBuilder(builder: *mut Builder) -> i32;
    fn AAudioStreamBuilder_delete(builder: Builder) -> i32;
    fn AAudioStreamBuilder_setDirection(builder: Builder, direction: i32);
    fn AAudioStreamBuilder_setSampleRate(builder: Builder, rate: i32);
    fn AAudioStreamBuilder_setChannelCount(builder: Builder, channels: i32);
    fn AAudioStreamBuilder_setFormat(builder: Builder, format: i32);
    fn AAudioStreamBuilder_setSharingMode(builder: Builder, mode: i32);
    fn AAudioStreamBuilder_setPerformanceMode(builder: Builder, mode: i32);
    fn AAudioStreamBuilder_setDataCallback(
        builder: Builder,
        callback: DataCallback,
        data: *mut c_void,
    );
    fn AAudioStreamBuilder_setErrorCallback(
        builder: Builder,
        callback: ErrorCallback,
        data: *mut c_void,
    );
    fn AAudioStreamBuilder_openStream(builder: Builder, stream: *mut Stream) -> i32;
    fn AAudioStream_requestStart(stream: Stream) -> i32;
    fn AAudioStream_requestStop(stream: Stream) -> i32;
    fn AAudioStream_close(stream: Stream) -> i32;
    fn AAudioStream_getFramesPerBurst(stream: Stream) -> i32;
    fn AAudioStream_getBufferCapacityInFrames(stream: Stream) -> i32;
    fn AAudioStream_setBufferSizeInFrames(stream: Stream, frames: i32) -> i32;
    fn AAudioStream_getBufferSizeInFrames(stream: Stream) -> i32;
    fn AAudioStream_getPerformanceMode(stream: Stream) -> i32;
    fn AAudioStream_getChannelCount(stream: Stream) -> i32;
    fn AAudioStream_getFormat(stream: Stream) -> i32;
    fn AAudioStream_getSampleRate(stream: Stream) -> i32;
}

#[link(name = "dl")]
unsafe extern "C" {
    fn dlopen(name: *const c_char, flags: i32) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> i32;
}

// These two setters first shipped in API 28. A strong reference would
// prevent even System.loadLibrary from working on Android 8.x.
unsafe fn set_attributes(builder: Builder) {
    type Setter = unsafe extern "C" fn(Builder, i32);
    const RTLD_NOW: i32 = if cfg!(target_pointer_width = "64") {
        2
    } else {
        0
    };
    let library = unsafe { dlopen(c"libaaudio.so".as_ptr(), RTLD_NOW) };
    if library.is_null() {
        return;
    }
    for (symbol, value) in [
        (c"AAudioStreamBuilder_setUsage", AAUDIO_USAGE_GAME),
        (
            c"AAudioStreamBuilder_setContentType",
            AAUDIO_CONTENT_TYPE_MUSIC,
        ),
    ] {
        let address = unsafe { dlsym(library, symbol.as_ptr()) };
        if !address.is_null() {
            // Both exact NDK symbols have the Setter ABI.
            let set = unsafe { std::mem::transmute::<*mut c_void, Setter>(address) };
            unsafe { set(builder, value) };
        }
    }
    unsafe { dlclose(library) };
}

struct CallbackState {
    ring: PcmRing,
    disconnected: AtomicBool,
    notify: Notify,
}

unsafe extern "C" fn data_callback(
    _: Stream,
    user_data: *mut c_void,
    audio_data: *mut c_void,
    num_frames: i32,
) -> i32 {
    let _ = catch_unwind(|| {
        if num_frames <= 0 || audio_data.is_null() || user_data.is_null() {
            return;
        }
        // The format was verified before start. AAudio supplies exclusive
        // storage for num_frames stereo frames, possibly uninitialized.
        let count = num_frames as usize * 2;
        let samples = audio_data.cast::<i16>();
        unsafe {
            samples.write_bytes(0, count);
            let state = &*user_data.cast::<CallbackState>();
            state
                .ring
                .consumer_read(slice::from_raw_parts_mut(samples, count));
        }
    });
    AAUDIO_CALLBACK_RESULT_CONTINUE
}

unsafe extern "C" fn error_callback(_: Stream, user_data: *mut c_void, _: i32) {
    let _ = catch_unwind(|| {
        if let Some(state) = unsafe { user_data.cast::<CallbackState>().as_ref() } {
            state.disconnected.store(true, Ordering::Release);
            state.notify.notify_one();
        }
    });
}

pub(crate) struct AAudioOutput {
    stream: Stream,
    state: Arc<CallbackState>,
    burst_frames: i32,
    buffer_frames: i32,
    performance_mode: i32,
}

impl AAudioOutput {
    pub(crate) fn open(paused: bool) -> Result<Self> {
        let state = Arc::new(CallbackState {
            ring: PcmRing::new(paused),
            disconnected: AtomicBool::new(false),
            notify: Notify::new(),
        });
        let data = Arc::as_ptr(&state).cast_mut().cast::<c_void>();
        let mut builder = ptr::null_mut();
        let mut stream = ptr::null_mut();
        // No fallible exits between builder creation and deletion. Once open,
        // the output guard owns cleanup even on a format or start failure.
        unsafe {
            ensure!(
                AAudio_createStreamBuilder(&mut builder) == 0 && !builder.is_null(),
                "audio_builder"
            );
            AAudioStreamBuilder_setDirection(builder, AAUDIO_DIRECTION_OUTPUT);
            AAudioStreamBuilder_setSampleRate(builder, RATE as i32);
            AAudioStreamBuilder_setChannelCount(builder, 2);
            AAudioStreamBuilder_setFormat(builder, AAUDIO_FORMAT_PCM_I16);
            AAudioStreamBuilder_setSharingMode(builder, AAUDIO_SHARING_MODE_SHARED);
            AAudioStreamBuilder_setPerformanceMode(builder, AAUDIO_PERFORMANCE_MODE_LOW_LATENCY);
            set_attributes(builder);
            AAudioStreamBuilder_setDataCallback(builder, data_callback, data);
            AAudioStreamBuilder_setErrorCallback(builder, error_callback, data);
            let result = AAudioStreamBuilder_openStream(builder, &mut stream);
            AAudioStreamBuilder_delete(builder);
            ensure!(result == 0 && !stream.is_null(), "audio_open");
            let burst = AAudioStream_getFramesPerBurst(stream);
            let cap = AAudioStream_getBufferCapacityInFrames(stream);
            let mut output = Self {
                stream,
                state,
                burst_frames: burst,
                buffer_frames: 0,
                performance_mode: AAudioStream_getPerformanceMode(stream),
            };
            ensure!(
                AAudioStream_getChannelCount(stream) == 2
                    && AAudioStream_getFormat(stream) == AAUDIO_FORMAT_PCM_I16
                    && AAudioStream_getSampleRate(stream) == RATE as i32,
                "audio_format"
            );
            ensure!(burst > 0 && cap > 0, "audio_capacity");
            let desired = burst.saturating_mul(2).max(192).min(cap);
            ensure!(
                AAudioStream_setBufferSizeInFrames(stream, desired) >= 0,
                "audio_buffer"
            );
            output.buffer_frames = AAudioStream_getBufferSizeInFrames(stream);
            ensure!(
                output.buffer_frames > 0 && AAudioStream_requestStart(stream) == 0,
                "audio_start"
            );
            Ok(output)
        }
    }

    pub(crate) fn ring(&self) -> &PcmRing {
        &self.state.ring
    }

    pub(crate) async fn disconnected(&self) {
        if !self.state.disconnected.load(Ordering::Acquire) {
            self.state.notify.notified().await;
        }
    }

    pub(crate) fn diagnostics(&self, event: &mut Value) {
        event["backend"] = json!("aaudio");
        event["burst_frames"] = json!(self.burst_frames);
        event["buffer_frames"] = json!(self.buffer_frames);
        event["performance_mode"] = json!(self.performance_mode);
    }
}

impl Drop for AAudioOutput {
    fn drop(&mut self) {
        // Never close on either callback thread. Keep the Arc backing both
        // user_data pointers alive until stop and close have completed.
        unsafe {
            AAudioStream_requestStop(self.stream);
            AAudioStream_close(self.stream);
        }
    }
}
