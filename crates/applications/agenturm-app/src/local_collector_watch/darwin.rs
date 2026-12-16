//! Native macOS FSEvents stream scheduled on a dedicated CFRunLoop thread.

use super::{EventAccumulator, MAX_EVENTS_PER_CALLBACK, RootTable, WatchShared};
use std::ffi::{CStr, CString, c_char, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

type CFIndex = isize;
type CFAllocatorRef = *mut c_void;
type CFArrayRef = *mut c_void;
type CFStringRef = *mut c_void;
type CFRunLoopRef = *mut c_void;
type CFRunLoopSourceRef = *mut c_void;
type FSEventStreamRef = *mut c_void;
type FSEventStreamEventId = u64;
type FSEventStreamEventFlags = u32;
type FSEventStreamCreateFlags = u32;

const FSEVENT_STREAM_ID_SINCE_NOW: FSEventStreamEventId = u64::MAX;
const CREATE_FLAG_WATCH_ROOT: FSEventStreamCreateFlags = 0x0000_0004;
const CREATE_FLAG_FILE_EVENTS: FSEventStreamCreateFlags = 0x0000_0010;
// Do not set kFSEventStreamCreateFlagUseCFTypes (0x1): without it eventPaths
// is a `char **` array matching service_callback's C-string parsing.
const CREATE_FLAGS: FSEventStreamCreateFlags = CREATE_FLAG_WATCH_ROOT | CREATE_FLAG_FILE_EVENTS;
const READY_TIMEOUT: Duration = Duration::from_secs(5);

#[allow(dead_code)]
#[repr(C)]
struct FSEventStreamContext {
    version: CFIndex,
    info: *mut c_void,
    retain: *const c_void,
    release: *const c_void,
    copy_description: *const c_void,
}

#[allow(dead_code)]
#[repr(C)]
struct CFRunLoopSourceContext {
    version: CFIndex,
    info: *mut c_void,
    retain: *const c_void,
    release: *const c_void,
    copy_description: *const c_void,
    equal: *const c_void,
    hash: *const c_void,
    schedule: *const c_void,
    cancel: *const c_void,
    perform: extern "C" fn(*mut c_void),
}

type FSEventStreamCallback = unsafe extern "C" fn(
    stream_ref: FSEventStreamRef,
    client_callback_info: *mut c_void,
    num_events: usize,
    event_paths: *mut c_void,
    event_flags: *mut FSEventStreamEventFlags,
    event_ids: *mut FSEventStreamEventId,
);

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFRunLoopDefaultMode: *const c_void;
    fn CFStringCreateWithFileSystemRepresentation(
        allocator: CFAllocatorRef,
        buffer: *const c_char,
    ) -> CFStringRef;
    fn CFArrayCreate(
        allocator: CFAllocatorRef,
        values: *const *const c_void,
        num_values: CFIndex,
        callbacks: *const c_void,
    ) -> CFArrayRef;
    fn CFRelease(value: *const c_void);
    fn CFRunLoopGetCurrent() -> CFRunLoopRef;
    fn CFRunLoopRun();
    fn CFRunLoopStop(run_loop: CFRunLoopRef);
    fn CFRunLoopWakeUp(run_loop: CFRunLoopRef);
    fn CFRunLoopSourceCreate(
        allocator: CFAllocatorRef,
        order: CFIndex,
        context: *mut CFRunLoopSourceContext,
    ) -> CFRunLoopSourceRef;
    fn CFRunLoopAddSource(run_loop: CFRunLoopRef, source: CFRunLoopSourceRef, mode: *const c_void);
    fn CFRunLoopRemoveSource(
        run_loop: CFRunLoopRef,
        source: CFRunLoopSourceRef,
        mode: *const c_void,
    );
    fn CFRunLoopSourceSignal(source: CFRunLoopSourceRef);
}

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    fn FSEventStreamCreate(
        allocator: CFAllocatorRef,
        callback: FSEventStreamCallback,
        context: *mut FSEventStreamContext,
        paths_to_watch: CFArrayRef,
        since_when: FSEventStreamEventId,
        latency: f64,
        flags: FSEventStreamCreateFlags,
    ) -> FSEventStreamRef;
    fn FSEventStreamScheduleWithRunLoop(
        stream: FSEventStreamRef,
        run_loop: CFRunLoopRef,
        run_loop_mode: *const c_void,
    );
    fn FSEventStreamStart(stream: FSEventStreamRef) -> u8;
    fn FSEventStreamStop(stream: FSEventStreamRef);
    fn FSEventStreamInvalidate(stream: FSEventStreamRef);
    fn FSEventStreamRelease(stream: FSEventStreamRef);
}

struct NativeControl {
    run_loop: AtomicPtr<c_void>,
    source: AtomicPtr<c_void>,
    /// Serializes signaling the source against clearing/releasing it on the
    /// worker thread so a concurrent stop cannot touch freed CF objects.
    lifecycle: Mutex<()>,
}

impl NativeControl {
    fn new() -> Self {
        Self {
            run_loop: AtomicPtr::new(ptr::null_mut()),
            source: AtomicPtr::new(ptr::null_mut()),
            lifecycle: Mutex::new(()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, ()> {
        self.lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn publish(&self, run_loop: CFRunLoopRef, source: CFRunLoopSourceRef) {
        let _guard = self.lock();
        self.run_loop.store(run_loop, Ordering::SeqCst);
        self.source.store(source, Ordering::SeqCst);
    }

    fn signal(&self) {
        let _guard = self.lock();
        let run_loop = self.run_loop.load(Ordering::SeqCst);
        let source = self.source.load(Ordering::SeqCst);
        if !run_loop.is_null() && !source.is_null() {
            // SAFETY: the worker publishes both pointers only while the run
            // loop source is live and clears them under this lock before
            // releasing the source/run loop.
            unsafe {
                CFRunLoopSourceSignal(source);
                CFRunLoopWakeUp(run_loop);
            }
        }
    }

    fn clear(&self) {
        let _guard = self.lock();
        self.run_loop.store(ptr::null_mut(), Ordering::SeqCst);
        self.source.store(ptr::null_mut(), Ordering::SeqCst);
    }
}

pub(super) struct NativeHandle {
    shared: Arc<WatchShared>,
    control: Arc<NativeControl>,
    worker: Option<JoinHandle<()>>,
}

impl NativeHandle {
    pub(super) fn start(
        shared: Arc<WatchShared>,
        table: Arc<RootTable>,
        coalesce: Duration,
    ) -> Result<Self, ()> {
        shared.stop.store(false, Ordering::SeqCst);
        let control = Arc::new(NativeControl::new());
        let (ready_sender, ready_receiver) = mpsc::channel();
        let latency = coalesce.as_secs_f64().clamp(0.01, 0.5);
        let worker_shared = Arc::clone(&shared);
        let worker_control = Arc::clone(&control);
        let worker = thread::Builder::new()
            .name("agenturm-fsevents-watch".into())
            .spawn(move || {
                run_worker(worker_shared, table, worker_control, latency, ready_sender);
            })
            .map_err(|_| ())?;
        match ready_receiver.recv_timeout(READY_TIMEOUT) {
            Ok(Ok(())) => Ok(Self {
                shared,
                control,
                worker: Some(worker),
            }),
            Ok(Err(())) => {
                let _ = worker.join();
                Err(())
            }
            Err(_) => {
                // The setup thread never became ready. Request stop and let
                // the worker finish if it is still alive.
                shared.stop.store(true, Ordering::SeqCst);
                control.signal();
                let _ = worker.join();
                Err(())
            }
        }
    }
}

impl Drop for NativeHandle {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.control.signal();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct CallbackContext {
    shared: Arc<WatchShared>,
    table: Arc<RootTable>,
}

extern "C" fn source_perform(_info: *mut c_void) {
    // SAFETY: CFRunLoopGetCurrent always returns the calling thread's run loop.
    unsafe {
        CFRunLoopStop(CFRunLoopGetCurrent());
    }
}

unsafe extern "C" fn service_callback(
    _stream: FSEventStreamRef,
    info: *mut c_void,
    num_events: usize,
    event_paths: *mut c_void,
    event_flags: *mut FSEventStreamEventFlags,
    _event_ids: *mut FSEventStreamEventId,
) {
    // No panic may cross the C callback boundary.
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if info.is_null() {
            return;
        }
        // SAFETY: `info` is the raw Arc pointer stored in FSEventStreamContext
        // by `run_worker`; the stream is invalidated/released before the Arc is
        // reclaimed, and callbacks only run on the stream's run-loop thread.
        let context = unsafe { &*(info as *const CallbackContext) };
        let mut accumulator = EventAccumulator::default();
        if num_events > MAX_EVENTS_PER_CALLBACK || event_paths.is_null() || event_flags.is_null() {
            accumulator.mark_overflow();
            context
                .shared
                .apply_accumulator(accumulator, Instant::now());
            return;
        }
        let paths = event_paths as *const *const c_char;
        for index in 0..num_events {
            // SAFETY: FSEvents supplies `num_events` flag/path entries. The
            // event_paths layout is `char **` because UseCFTypes is not set.
            let (flags, path_pointer) = unsafe { (*event_flags.add(index), *paths.add(index)) };
            if path_pointer.is_null() {
                accumulator.mark_overflow();
                break;
            }
            // SAFETY: each path is a NUL-terminated filesystem string owned by
            // FSEvents for the duration of this callback.
            let bytes = unsafe { CStr::from_ptr(path_pointer).to_bytes() };
            let path = Path::new(std::ffi::OsStr::from_bytes(bytes));
            accumulator.observe_fsevent_flags(&context.table, flags, path);
        }
        context
            .shared
            .apply_accumulator(accumulator, Instant::now());
    }));
}

fn run_worker(
    shared: Arc<WatchShared>,
    table: Arc<RootTable>,
    control: Arc<NativeControl>,
    latency: f64,
    ready: mpsc::Sender<Result<(), ()>>,
) {
    let mut run_loop_ptr = ptr::null_mut();
    let mut source_ptr = ptr::null_mut();
    let mut stream_ptr = ptr::null_mut();
    let mut stream_started = false;
    let mut source_added = false;
    let mut array_ptr = ptr::null_mut();
    let mut strings: Vec<CFStringRef> = Vec::new();
    let mut context_ptr: *mut c_void = ptr::null_mut();

    let setup = (|| -> Result<(), ()> {
        let targets = table.targets();
        if targets.is_empty() {
            return Err(());
        }
        let mut values = Vec::with_capacity(targets.len());
        for target in targets {
            let bytes = target.as_os_str().as_bytes();
            let path = CString::new(bytes).map_err(|_| ())?;
            // SAFETY: allocator null requests the default allocator, and the
            // C string stays alive for the duration of the call.
            let string = unsafe {
                CFStringCreateWithFileSystemRepresentation(ptr::null_mut(), path.as_ptr())
            };
            if string.is_null() {
                return Err(());
            }
            strings.push(string);
            values.push(string as *const c_void);
        }
        // SAFETY: values contains live CFString pointers; null callbacks mean
        // the array does not retain them, and `strings` releases them only
        // after the stream is released.
        array_ptr = unsafe {
            CFArrayCreate(
                ptr::null_mut(),
                values.as_ptr(),
                values.len() as CFIndex,
                ptr::null(),
            )
        };
        if array_ptr.is_null() {
            return Err(());
        }

        // SAFETY: CFRunLoopGetCurrent returns this worker thread's run loop.
        run_loop_ptr = unsafe { CFRunLoopGetCurrent() };
        let mut source_context = CFRunLoopSourceContext {
            version: 0,
            info: ptr::null_mut(),
            retain: ptr::null(),
            release: ptr::null(),
            copy_description: ptr::null(),
            equal: ptr::null(),
            hash: ptr::null(),
            schedule: ptr::null(),
            cancel: ptr::null(),
            perform: source_perform,
        };
        // SAFETY: source_context is a valid, correctly laid out context.
        source_ptr = unsafe { CFRunLoopSourceCreate(ptr::null_mut(), 0, &mut source_context) };
        if source_ptr.is_null() {
            return Err(());
        }

        let callback_context = Arc::new(CallbackContext {
            shared: Arc::clone(&shared),
            table: Arc::clone(&table),
        });
        context_ptr = Arc::into_raw(callback_context) as *mut c_void;
        let mut stream_context = FSEventStreamContext {
            version: 0,
            info: context_ptr,
            retain: ptr::null(),
            release: ptr::null(),
            copy_description: ptr::null(),
        };
        // SAFETY: pointers and context satisfy FSEventStreamCreate's contract.
        stream_ptr = unsafe {
            FSEventStreamCreate(
                ptr::null_mut(),
                service_callback,
                &mut stream_context,
                array_ptr,
                FSEVENT_STREAM_ID_SINCE_NOW,
                latency,
                CREATE_FLAGS,
            )
        };
        if stream_ptr.is_null() {
            return Err(());
        }
        // SAFETY: run_loop_ptr/source_ptr/array_ptr were just created valid.
        unsafe {
            CFRunLoopAddSource(run_loop_ptr, source_ptr, kCFRunLoopDefaultMode);
            source_added = true;
            FSEventStreamScheduleWithRunLoop(stream_ptr, run_loop_ptr, kCFRunLoopDefaultMode);
        }
        // SAFETY: stream_ptr is a valid created stream.
        if unsafe { FSEventStreamStart(stream_ptr) } == 0 {
            return Err(());
        }
        stream_started = true;
        control.publish(run_loop_ptr, source_ptr);
        Ok(())
    })();

    if setup.is_err() {
        cleanup(
            run_loop_ptr,
            source_ptr,
            source_added,
            stream_ptr,
            stream_started,
            array_ptr,
            &strings,
            context_ptr,
        );
        let _ = ready.send(Err(()));
        return;
    }
    let _ = ready.send(Ok(()));
    if shared.stop.load(Ordering::SeqCst) {
        // A stop requested before the run loop starts is handled by the
        // signaled source once CFRunLoopRun enters its first iteration.
        // SAFETY: source/run loop pointers are live on this worker thread.
        unsafe {
            CFRunLoopSourceSignal(source_ptr);
        }
    }
    // SAFETY: the stream and source are scheduled on this thread's default
    // run loop; `source_perform` stops it when Drop signals the source.
    unsafe {
        CFRunLoopRun();
    }
    // Unpublish before releasing the run loop source so a concurrent Drop
    // cannot signal a freed source.
    control.clear();
    cleanup(
        run_loop_ptr,
        source_ptr,
        source_added,
        stream_ptr,
        stream_started,
        array_ptr,
        &strings,
        context_ptr,
    );
}

#[allow(clippy::too_many_arguments)]
fn cleanup(
    run_loop: CFRunLoopRef,
    source: CFRunLoopSourceRef,
    source_added: bool,
    stream: FSEventStreamRef,
    stream_started: bool,
    array: CFArrayRef,
    strings: &[CFStringRef],
    context: *mut c_void,
) {
    // SAFETY: every pointer is either null or was created by the setup above
    // and is released exactly once on the worker thread.
    unsafe {
        if !stream.is_null() {
            if stream_started {
                FSEventStreamStop(stream);
            }
            FSEventStreamInvalidate(stream);
            FSEventStreamRelease(stream);
        }
        if !context.is_null() {
            drop(Arc::from_raw(context as *const CallbackContext));
        }
        for string in strings {
            CFRelease(*string as *const c_void);
        }
        if !array.is_null() {
            CFRelease(array as *const c_void);
        }
        if source_added && !run_loop.is_null() && !source.is_null() {
            CFRunLoopRemoveSource(run_loop, source, kCFRunLoopDefaultMode);
        }
        if !source.is_null() {
            CFRelease(source as *const c_void);
        }
    }
}
