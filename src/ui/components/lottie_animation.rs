//! Lottie (TGS) sticker animation widget.
//!
//! Files are decompressed and validated on a shared background thread and drawn with the
//! `rlottie` crate (librlottie) in a process of its own; the main thread only uploads finished
//! frames as textures and advances the frame position from the widget's frame clock.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, OnceLock};
use std::time::Duration;

use gtk::gdk;
use gtk::glib;
use gtk::graphene;
use gtk::prelude::*;
use gtk::subclass::prelude::*;

/// Largest accepted compressed `.tgs` file.
const MAX_COMPRESSED_BYTES: u64 = 2 * 1024 * 1024;
/// Largest accepted decompressed Lottie JSON document.
const MAX_JSON_BYTES: u64 = 4 * 1024 * 1024;
/// Largest accepted composition width/height.
const MAX_DIMENSION: f64 = 4096.0;
/// Highest accepted frame rate.
const MAX_FRAME_RATE: f64 = 240.0;
/// Highest accepted frame count.
const MAX_FRAMES: f64 = 10_000.0;
/// Largest rendered frame edge in device pixels.
const MAX_RENDER_EDGE: i32 = 1024;
/// Longest wait for the renderer process. A sticker frame takes a few milliseconds.
const ANSWER_LIMIT: Duration = Duration::from_secs(1);
/// Longest wait for its first sign of life. A slow disk is not the fault of the first sticker.
const START_LIMIT: Duration = Duration::from_secs(10);
/// Most memory the renderer process may allocate.
const RENDERER_MEMORY: libc::rlim_t = 1 << 30;
/// Without work for this long, the renderer process ends and gives its memory back.
const IDLE_LIMIT: Duration = Duration::from_secs(60);
/// Per-widget budget for cached frame textures. An animation of which less than half fits is
/// not cached: the full budget would save rendering only a few of its frames per loop.
const MAX_CACHE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Meta {
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) frame_rate: f64,
    pub(crate) frames: usize,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum LoadError {
    #[error("cannot read file: {0}")]
    Io(#[from] std::io::Error),
    #[error("compressed file is too large")]
    CompressedTooLarge,
    #[error("not a valid gzip stream")]
    BadGzip,
    #[error("decompressed data is too large")]
    DecompressedTooLarge,
    #[error("not a valid Lottie document: {0}")]
    BadJson(String),
    #[error("unsupported animation parameters: {0}")]
    BadParameters(String),
    #[error("cannot start the renderer process: {0}")]
    Start(io::Error),
    #[error("the renderer process failed: {0}")]
    Renderer(io::Error),
    #[error("the file has ended the renderer process before")]
    Refused,
}

/// Validates composition parameters before anything is rendered.
fn check_meta(width: f64, height: f64, frame_rate: f64, frames: f64) -> Result<Meta, LoadError> {
    let ok_dim = |v: f64| v.is_finite() && (1.0..=MAX_DIMENSION).contains(&v);
    if !ok_dim(width) || !ok_dim(height) {
        return Err(LoadError::BadParameters(format!("size {width}x{height}")));
    }
    if !frame_rate.is_finite() || frame_rate <= 0.0 || frame_rate > MAX_FRAME_RATE {
        return Err(LoadError::BadParameters(format!("frame rate {frame_rate}")));
    }
    if !frames.is_finite() || !(1.0..=MAX_FRAMES).contains(&frames) {
        return Err(LoadError::BadParameters(format!("frame count {frames}")));
    }
    Ok(Meta {
        width: width as usize,
        height: height as usize,
        frame_rate,
        frames: frames as usize,
    })
}

/// Decompresses (with a hard size cap) and validates a `.tgs` byte stream. Returns the
/// Lottie JSON and its composition parameters.
fn decode_tgs(compressed: &[u8]) -> Result<(Vec<u8>, Meta), LoadError> {
    if compressed.len() as u64 > MAX_COMPRESSED_BYTES {
        return Err(LoadError::CompressedTooLarge);
    }
    let mut json = Vec::new();
    flate2::read::GzDecoder::new(compressed)
        .take(MAX_JSON_BYTES + 1)
        .read_to_end(&mut json)
        .map_err(|_| LoadError::BadGzip)?;
    if json.len() as u64 > MAX_JSON_BYTES {
        return Err(LoadError::DecompressedTooLarge);
    }
    if json.contains(&0) {
        return Err(LoadError::BadJson("NUL byte".into()));
    }
    let value: serde_json::Value =
        serde_json::from_slice(&json).map_err(|e| LoadError::BadJson(e.to_string()))?;
    let num = |key: &str| {
        value
            .get(key)
            .and_then(serde_json::Value::as_f64)
            .ok_or_else(|| LoadError::BadJson(format!("missing numeric `{key}`")))
    };
    let meta = check_meta(num("w")?, num("h")?, num("fr")?, num("op")? - num("ip")?)?;
    Ok((json, meta))
}

fn load_tgs(path: &Path) -> Result<(Vec<u8>, Meta), LoadError> {
    let mut compressed = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_COMPRESSED_BYTES + 1)
        .read_to_end(&mut compressed)?;
    decode_tgs(&compressed)
}

// Background renderer

enum Event {
    Loaded(Meta),
    Failed(String),
    Frame {
        frame: usize,
        width: i32,
        height: i32,
        data: glib::Bytes,
    },
}

enum Command {
    Load {
        id: u64,
        path: PathBuf,
        events: async_channel::Sender<Event>,
    },
    Render {
        id: u64,
        frame: usize,
        width: i32,
        height: i32,
    },
    Drop {
        id: u64,
    },
}

struct Job {
    path: PathBuf,
    events: async_channel::Sender<Event>,
    frames: usize,
}

/// rlottie's rasterizer starts one thread per CPU (`std::thread::hardware_concurrency()`) the
/// first time it draws and has no setting for it. Every frame is drawn on one thread of the
/// renderer process, so the answer given there sizes the pool: four threads draw a sticker frame
/// as fast as 32, with less CPU and far fewer context switches.
const RLOTTIE_THREADS: libc::c_uint = 4;

thread_local! {
    static ON_RENDER_THREAD: Cell<bool> = const { Cell::new(false) };
}

/// Takes the place of libstdc++'s `std::thread::hardware_concurrency()` for every library in
/// the process (build.rs exports it from the executable). Only the render thread gets the cap;
/// every other caller gets libstdc++'s own answer.
#[export_name = "_ZNSt6thread20hardware_concurrencyEv"]
pub extern "C" fn rlottie_hardware_concurrency() -> libc::c_uint {
    let cpus = libstdcxx_hardware_concurrency();
    if ON_RENDER_THREAD.with(Cell::get) {
        cpus.min(RLOTTIE_THREADS)
    } else {
        cpus
    }
}

fn libstdcxx_hardware_concurrency() -> libc::c_uint {
    static REAL: OnceLock<Option<extern "C" fn() -> libc::c_uint>> = OnceLock::new();
    let real = REAL.get_or_init(|| {
        // SAFETY: RTLD_NEXT skips this executable, so a hit is libstdc++'s
        // `unsigned int std::thread::hardware_concurrency() noexcept`.
        let p = unsafe { libc::dlsym(libc::RTLD_NEXT, c"_ZNSt6thread20hardware_concurrencyEv".as_ptr()) };
        (!p.is_null()).then(|| unsafe {
            std::mem::transmute::<*mut libc::c_void, extern "C" fn() -> libc::c_uint>(p)
        })
    });
    match real {
        Some(f) => f(),
        None => std::thread::available_parallelism().map_or(1, |n| n.get() as libc::c_uint),
    }
}

fn worker() -> &'static mpsc::Sender<Command> {
    static WORKER: OnceLock<mpsc::Sender<Command>> = OnceLock::new();
    WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("lottie-render".into())
            .spawn(move || worker_main(rx));
        if let Err(e) = spawned {
            log::warn!("Cannot start the Lottie render thread: {e}");
        }
        tx
    })
}

fn send_command(command: Command) {
    // A failed send only means the render thread is gone; animations then stay blank.
    let _ = worker().send(command);
}

/// Cache key for rlottie's model cache. A collision would render one sticker as another, so
/// it is a SHA-256 prefix rather than a 64-bit hash with fixed keys.
fn content_key(json: &[u8]) -> String {
    let digest = crate::security::sha256(json);
    let hex: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
    format!("apsis-{hex}")
}

// Renderer process
//
// Stickers are files from strangers and librlottie is C++. A file that crashes it, hangs it or
// fills the memory may cost that one animation, never the app, so librlottie runs in a process of
// its own: this program started again, answering on a socket.

/// A request or an answer: what to do (or whether it worked), the animation, three numbers.
type Message = [u64; 5];

/// The first number is the length of the document that follows.
const LOAD: u64 = 1;
/// The numbers are frame, width and height. The answer is the pixels alone.
const RENDER: u64 = 2;
/// Not answered.
const DROP: u64 = 3;
/// The renderer process says this once, when it has started.
const READY: Message = [0; 5];

fn write_message(socket: &mut UnixStream, message: Message) -> io::Result<()> {
    socket.write_all(&message.map(u64::to_ne_bytes).concat())
}

fn read_message(socket: &mut UnixStream) -> io::Result<Message> {
    let mut bytes = [0; 40];
    socket.read_exact(&mut bytes)?;
    Ok(std::array::from_fn(|i| {
        u64::from_ne_bytes(std::array::from_fn(|j| bytes[i * 8 + j]))
    }))
}

/// The renderer process at work, until the app closes the socket.
fn serve(mut app: UnixStream) -> io::Result<()> {
    ON_RENDER_THREAD.with(|t| t.set(true));
    write_message(&mut app, READY)?;
    let mut animations = HashMap::new();
    loop {
        let [request, id, a, b, c] = read_message(&mut app)?;
        match request {
            LOAD => {
                let mut json = vec![0; a as usize];
                app.read_exact(&mut json)?;
                let key = content_key(&json);
                let mut answer = [0; 5];
                if let Some(animation) = rlottie::Animation::from_data(json, key, "") {
                    let size = animation.size();
                    answer = [
                        1,
                        size.width as u64,
                        size.height as u64,
                        animation.framerate().to_bits(),
                        animation.totalframe() as u64,
                    ];
                    animations.insert(id, animation);
                }
                write_message(&mut app, answer)?;
            }
            RENDER => {
                let animation = animations.get_mut(&id).ok_or(io::ErrorKind::NotFound)?;
                let mut surface = rlottie::Surface::new(rlottie::Size::new(b as usize, c as usize));
                animation.render(a as usize, &mut surface);
                app.write_all(surface.data_as_bytes())?;
            }
            _ => {
                animations.remove(&id);
            }
        }
    }
}

/// The app's end of a renderer process.
struct Renderer {
    process: process::Child,
    socket: UnixStream,
    loaded: HashSet<u64>,
}

impl Renderer {
    fn start() -> io::Result<Self> {
        let (socket, theirs) = UnixStream::pair()?;
        socket.set_read_timeout(Some(START_LIMIT))?;
        socket.set_write_timeout(Some(ANSWER_LIMIT))?;
        // Also right after an upgrade has replaced the file on disk.
        let process = process::Command::new("/proc/self/exe")
            .arg0("apsis-messenger")
            .args(RENDERER_ARGS)
            .stdin(OwnedFd::from(theirs))
            .stdout(process::Stdio::null())
            .spawn()?;
        let mut renderer = Self {
            process,
            socket,
            loaded: HashSet::new(),
        };
        read_message(&mut renderer.socket)?;
        renderer.socket.set_read_timeout(Some(ANSWER_LIMIT))?;
        Ok(renderer)
    }

    /// The answer is 0, or 1 with width, height, frame rate (its bits) and number of frames.
    fn load(&mut self, id: u64, json: &[u8]) -> io::Result<Message> {
        write_message(&mut self.socket, [LOAD, id, json.len() as u64, 0, 0])?;
        self.socket.write_all(json)?;
        let answer = read_message(&mut self.socket)?;
        if answer[0] == 1 {
            self.loaded.insert(id);
        }
        Ok(answer)
    }

    fn render(&mut self, id: u64, frame: usize, width: i32, height: i32) -> io::Result<Vec<u8>> {
        let request = [RENDER, id, frame as u64, width as u64, height as u64];
        write_message(&mut self.socket, request)?;
        let mut pixels = vec![0; width as usize * height as usize * 4];
        self.socket.read_exact(&mut pixels)?;
        Ok(pixels)
    }

    fn drop_animation(&mut self, id: u64) {
        if self.loaded.remove(&id) {
            // If the process is gone, the next request notices.
            let _ = write_message(&mut self.socket, [DROP, id, 0, 0, 0]);
        }
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

#[cfg(not(test))]
const RENDERER_ARGS: &[&str] = &[LottieAnimation::RENDERER_ARG];
/// The test program has another `main`: there, a test is the renderer process.
#[cfg(test)]
const RENDERER_ARGS: &[&str] = &[
    "--ignored",
    "--exact",
    "ui::components::lottie_animation::tests::renderer_process",
];

/// Starts renderer processes as they are needed.
#[derive(Default)]
struct Renderers {
    running: Option<Renderer>,
    /// Files that ended a fresh renderer. They are not tried again.
    refused: HashSet<PathBuf>,
}

impl Renderers {
    fn ask<T>(
        &mut self,
        request: impl FnOnce(&mut Renderer) -> io::Result<T>,
    ) -> Result<T, LoadError> {
        let renderer = match &mut self.running {
            Some(renderer) => renderer,
            none => none.insert(Renderer::start().map_err(LoadError::Start)?),
        };
        request(renderer).map_err(|e| {
            self.running = None;
            LoadError::Renderer(e)
        })
    }

    fn load(&mut self, id: u64, path: &Path) -> Result<Meta, LoadError> {
        let (json, declared) = load_tgs(path)?;
        let [accepted, width, height, frame_rate, frames] =
            self.ask(|renderer| renderer.load(id, &json))?;
        if accepted == 0 {
            return Err(LoadError::BadJson("rlottie rejected it".into()));
        }
        check_meta(
            width as f64,
            height as f64,
            f64::from_bits(frame_rate),
            // librlottie 0.2 also counts the empty frame after the last one.
            (frames as usize).min(declared.frames) as f64,
        )
    }

    fn render(
        &mut self,
        id: u64,
        path: &Path,
        frame: usize,
        width: i32,
        height: i32,
    ) -> Result<Vec<u8>, LoadError> {
        if !self.running.as_ref().is_some_and(|r| r.loaded.contains(&id)) {
            self.load(id, path)?;
        }
        self.ask(|renderer| renderer.render(id, frame, width, height))
    }

    /// Does `work` on the file at `path`. If that ends the renderer, a fresh one gets a second
    /// try: an earlier file may have damaged the first one.
    fn attempt<T>(
        &mut self,
        path: &Path,
        work: impl Fn(&mut Self) -> Result<T, LoadError>,
    ) -> Result<T, LoadError> {
        if self.refused.contains(path) {
            return Err(LoadError::Refused);
        }
        let first = work(self);
        if !matches!(first, Err(LoadError::Renderer(_))) {
            return first;
        }
        let second = work(self);
        if matches!(second, Err(LoadError::Renderer(_))) {
            self.refused.insert(path.to_path_buf());
        }
        second
    }
}

fn worker_main(rx: mpsc::Receiver<Command>) {
    let mut jobs: HashMap<u64, Job> = HashMap::new();
    let mut renderers = Renderers::default();
    loop {
        let command = match renderers.running {
            Some(_) => rx.recv_timeout(IDLE_LIMIT),
            None => rx.recv().map_err(Into::into),
        };
        let command = match command {
            Ok(command) => command,
            // The animations load again when they are drawn again.
            Err(mpsc::RecvTimeoutError::Timeout) => {
                renderers.running = None;
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        };
        match command {
            Command::Load { id, path, events } => {
                let event = match renderers.attempt(&path, |r| r.load(id, &path)) {
                    Ok(meta) => {
                        let frames = meta.frames;
                        jobs.insert(id, Job { path, events: events.clone(), frames });
                        Event::Loaded(meta)
                    }
                    Err(e) => Event::Failed(e.to_string()),
                };
                let _ = events.send_blocking(event);
            }
            Command::Render {
                id,
                frame,
                width,
                height,
            } => {
                let Some(job) = jobs.get(&id) else {
                    continue;
                };
                let (w, h) = (width.clamp(1, MAX_RENDER_EDGE), height.clamp(1, MAX_RENDER_EDGE));
                let drawn = frame.min(job.frames.saturating_sub(1));
                let pixels =
                    renderers.attempt(&job.path, |r| r.render(id, &job.path, drawn, w, h));
                let failed = pixels.is_err();
                let event = match pixels {
                    Ok(pixels) => Event::Frame {
                        frame,
                        width: w,
                        height: h,
                        data: glib::Bytes::from_owned(pixels),
                    },
                    Err(e) => Event::Failed(e.to_string()),
                };
                if job.events.send_blocking(event).is_err() || failed {
                    jobs.remove(&id);
                    if let Some(renderer) = &mut renderers.running {
                        renderer.drop_animation(id);
                    }
                }
            }
            Command::Drop { id } => {
                jobs.remove(&id);
                if let Some(renderer) = &mut renderers.running {
                    renderer.drop_animation(id);
                }
            }
        }
    }
}

// Widget

mod imp {
    use super::*;

    #[derive(Default)]
    pub(crate) struct LottieAnimation {
        pub(super) id: Cell<u64>,
        pub(super) meta: Cell<Option<Meta>>,
        pub(super) failed: Cell<bool>,
        pub(super) playing: Cell<bool>,
        pub(super) looping: Cell<bool>,
        pub(super) use_cache: Cell<bool>,
        /// Playback position in frames, `0.0..frames`.
        pub(super) position: Cell<f64>,
        pub(super) last_tick_us: Cell<Option<i64>>,
        pub(super) tick: RefCell<Option<gtk::TickCallbackId>>,
        pub(super) texture: RefCell<Option<gdk::Texture>>,
        /// Frame and pixel size of `texture`.
        pub(super) shown: Cell<Option<(usize, i32, i32)>>,
        /// Frame index requested from the renderer and not yet delivered.
        pub(super) in_flight: Cell<Option<(usize, i32, i32)>>,
        /// Bumped when a seek or resize invalidates renders already requested.
        pub(super) generation: Cell<u64>,
        /// Value of `generation` when the outstanding render was requested.
        pub(super) in_flight_generation: Cell<u64>,
        pub(super) cache: RefCell<HashMap<usize, gdk::Texture>>,
        pub(super) cache_size: Cell<(i32, i32)>,
        pub(super) cache_bytes: Cell<usize>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for LottieAnimation {
        const NAME: &'static str = "ApsisLottieAnimation";
        type Type = super::LottieAnimation;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("lottieanimation");
        }
    }

    impl ObjectImpl for LottieAnimation {
        fn properties() -> &'static [glib::ParamSpec] {
            static PROPERTIES: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPERTIES.get_or_init(|| {
                vec![
                    glib::ParamSpecBoolean::builder("playing")
                        .read_only()
                        .build(),
                    glib::ParamSpecDouble::builder("progress")
                        .minimum(0.0)
                        .maximum(1.0)
                        .explicit_notify()
                        .build(),
                ]
            })
        }

        fn set_property(&self, _id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            match pspec.name() {
                "progress" => {
                    if let Ok(v) = value.get::<f64>() {
                        self.obj().set_progress(v);
                    }
                }
                name => log::warn!("Unsupported property `{name}`"),
            }
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            match pspec.name() {
                "playing" => self.obj().is_playing().to_value(),
                "progress" => self.obj().progress().to_value(),
                _ => glib::Value::from_type(glib::Type::INVALID),
            }
        }

        fn dispose(&self) {
            if let Some(id) = self.tick.take() {
                id.remove();
            }
            if self.id.get() != 0 {
                send_command(Command::Drop { id: self.id.get() });
                self.id.set(0);
            }
        }
    }

    impl WidgetImpl for LottieAnimation {
        fn measure(&self, _: gtk::Orientation, _: i32) -> (i32, i32, i32, i32) {
            let natural = self.meta.get().map_or(0, |m| m.width.max(m.height) as i32);
            (0, natural, -1, -1)
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.parent_size_allocate(width, height, baseline);
            self.generation.set(self.generation.get().wrapping_add(1));
            self.obj().request_current_frame();
        }

        fn map(&self) {
            self.parent_map();
            self.obj().ensure_ticking();
            self.obj().request_current_frame();
        }

        fn unmap(&self) {
            if let Some(id) = self.tick.take() {
                id.remove();
            }
            self.last_tick_us.set(None);
            // Hidden widgets (scrolled away, closed picker, window in the background) keep only
            // the frame on screen; the cache refills on the next loop after mapping again.
            self.cache.borrow_mut().clear();
            self.cache_bytes.set(0);
            self.parent_unmap();
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let Some(texture) = &*self.texture.borrow() else {
                return;
            };
            let (w, h) = (obj.width() as f32, obj.height() as f32);
            let (tw, th) = (texture.width() as f32, texture.height() as f32);
            if w <= 0.0 || h <= 0.0 || tw <= 0.0 || th <= 0.0 {
                return;
            }
            let scale = (w / tw).min(h / th);
            let (dw, dh) = (tw * scale, th * scale);
            snapshot.append_texture(
                texture,
                &graphene::Rect::new((w - dw) / 2.0, (h - dh) / 2.0, dw, dh),
            );
        }
    }
}

glib::wrapper! {
    /// Widget playing a Telegram `.tgs` Lottie sticker.
    pub(crate) struct LottieAnimation(ObjectSubclass<imp::LottieAnimation>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl LottieAnimation {
    /// The argument that makes this program the renderer process, see `main`.
    pub(crate) const RENDERER_ARG: &'static str = "--lottie-renderer";

    /// The renderer process: draws for the app on the other end of standard input.
    pub(crate) fn run_renderer() {
        let memory = libc::rlimit {
            rlim_cur: RENDERER_MEMORY,
            rlim_max: RENDERER_MEMORY,
        };
        // SAFETY: system calls with valid arguments. One that fails only loses its protection.
        unsafe {
            // TDLib does not mark its files and connections as closed for new programs.
            libc::close_range(3, libc::c_uint::MAX, 0);
            // End with the app, even in the middle of a frame that never ends.
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong);
            // A sticker made to crash librlottie is not worth a crash report.
            libc::prctl(libc::PR_SET_DUMPABLE, 0 as libc::c_ulong);
            libc::prctl(libc::PR_SET_NAME, c"apsis-lottie".as_ptr());
            libc::setrlimit(libc::RLIMIT_DATA, &memory);
        }
        if let Ok(socket) = io::stdin().as_fd().try_clone_to_owned() {
            // The error is the end of the app's requests.
            let _ = serve(socket.into());
        }
    }

    /// Has a renderer process draw an empty animation (`--sandbox-probe`).
    pub(crate) fn probe_renderer() -> io::Result<()> {
        let mut renderer = Renderer::start()?;
        renderer.load(1, br#"{"v":"5.5.2","fr":60,"ip":0,"op":60,"w":8,"h":8,"layers":[]}"#)?;
        renderer.render(1, 0, 8, 8).map(drop)
    }

    #[cfg(feature = "qa")]
    pub(crate) fn qa_has_frame(&self) -> bool {
        self.imp().texture.borrow().is_some()
    }

    /// Creates the widget and starts loading `path` in the background. Loading problems
    /// are logged and leave the widget blank and not playing.
    pub(crate) fn from_filename(path: impl AsRef<Path>) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);

        let obj: Self = glib::Object::new();
        let imp = obj.imp();
        imp.use_cache.set(true);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        imp.id.set(id);

        let (events, receiver) = async_channel::unbounded();
        send_command(Command::Load {
            id,
            path: path.as_ref().to_path_buf(),
            events,
        });

        let weak = obj.downgrade();
        glib::spawn_future_local(async move {
            while let Ok(event) = receiver.recv().await {
                let Some(obj) = weak.upgrade() else {
                    break;
                };
                obj.handle_event(event);
            }
        });
        obj
    }

    pub(crate) fn play(&self) {
        let imp = self.imp();
        if imp.failed.get() {
            return;
        }
        if let Some(meta) = imp.meta.get() {
            if !imp.looping.get() && imp.position.get() >= (meta.frames.saturating_sub(1)) as f64 {
                imp.position.set(0.0);
            }
        }
        self.set_playing(true);
        self.ensure_ticking();
    }

    pub(crate) fn pause(&self) {
        self.set_playing(false);
    }

    pub(crate) fn is_playing(&self) -> bool {
        self.imp().playing.get()
    }

    pub(crate) fn set_loop(&self, looping: bool) {
        self.imp().looping.set(looping);
    }

    /// Enables or disables caching of rendered frames (bounded to a few MiB).
    pub(crate) fn use_cache(&self, use_cache: bool) {
        let imp = self.imp();
        imp.use_cache.set(use_cache);
        if !use_cache {
            imp.cache.borrow_mut().clear();
            imp.cache_bytes.set(0);
        }
    }

    /// Playback position as a fraction of the animation, `0.0..=1.0`.
    pub(crate) fn progress(&self) -> f64 {
        let imp = self.imp();
        match imp.meta.get() {
            Some(meta) => (imp.position.get() / meta.frames as f64).clamp(0.0, 1.0),
            None => 0.0,
        }
    }

    /// Seeks to a fraction of the animation.
    pub(crate) fn set_progress(&self, progress: f64) {
        let imp = self.imp();
        let progress = if progress.is_finite() {
            progress.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if let Some(meta) = imp.meta.get() {
            let last = meta.frames.saturating_sub(1) as f64;
            imp.position.set((progress * meta.frames as f64).min(last));
            imp.generation.set(imp.generation.get().wrapping_add(1));
            self.request_current_frame();
        } else {
            // Applied once the document is loaded.
            imp.position.set(progress);
        }
        self.notify("progress");
    }

    fn set_playing(&self, playing: bool) {
        let imp = self.imp();
        if imp.playing.replace(playing) != playing {
            self.notify("playing");
        }
    }

    fn handle_event(&self, event: Event) {
        let imp = self.imp();
        match event {
            Event::Loaded(meta) => {
                // A position stored before loading is a fraction.
                let pending = imp.position.get();
                let last = meta.frames.saturating_sub(1) as f64;
                imp.position.set(if pending > 0.0 {
                    (pending * meta.frames as f64).min(last)
                } else {
                    0.0
                });
                imp.meta.set(Some(meta));
                self.queue_resize();
                self.ensure_ticking();
                self.request_current_frame();
            }
            Event::Failed(error) => {
                log::warn!("Cannot load a Lottie animation: {error}");
                imp.failed.set(true);
                self.set_playing(false);
            }
            Event::Frame {
                frame,
                width,
                height,
                data,
            } => {
                imp.in_flight.set(None);
                // A result that a seek or resize overtook is dropped; otherwise it is the
                // latest completed frame and is shown even if playback has moved on, so a
                // slow renderer never leaves the sticker blank.
                let current = imp.in_flight_generation.get() == imp.generation.get();
                let stride = width as usize * 4;
                if current && data.len() == stride * height as usize {
                    let texture: gdk::Texture = gdk::MemoryTexture::new(
                        width,
                        height,
                        gdk::MemoryFormat::B8g8r8a8Premultiplied,
                        &data,
                        stride,
                    )
                    .upcast();
                    self.store_in_cache(frame, width, height, &texture);
                    imp.texture.replace(Some(texture));
                    imp.shown.set(Some((frame, width, height)));
                    self.queue_draw();
                }
                self.request_current_frame();
            }
        }
    }

    fn store_in_cache(&self, frame: usize, width: i32, height: i32, texture: &gdk::Texture) {
        let imp = self.imp();
        if !imp.use_cache.get() {
            return;
        }
        if imp.cache_size.get() != (width, height) {
            imp.cache.borrow_mut().clear();
            imp.cache_bytes.set(0);
            imp.cache_size.set((width, height));
        }
        let bytes = width as usize * height as usize * 4;
        let frames = imp.meta.get().map_or(usize::MAX, |m| m.frames);
        if frames.saturating_mul(bytes) > 2 * MAX_CACHE_BYTES {
            return;
        }
        if imp.cache_bytes.get() + bytes <= MAX_CACHE_BYTES {
            if imp.cache.borrow_mut().insert(frame, texture.clone()).is_none() {
                imp.cache_bytes.set(imp.cache_bytes.get() + bytes);
            }
        }
    }

    fn current_frame(&self) -> usize {
        let imp = self.imp();
        let last = imp.meta.get().map_or(0, |m| m.frames.saturating_sub(1));
        (imp.position.get().max(0.0) as usize).min(last)
    }

    /// Render size in device pixels: the intrinsic aspect fitted into the allocation.
    fn target_size(&self) -> Option<(i32, i32)> {
        let meta = self.imp().meta.get()?;
        let scale = self.scale_factor().max(1);
        let (w, h) = (self.width() * scale, self.height() * scale);
        if w <= 0 || h <= 0 {
            return None;
        }
        let fit = (w as f64 / meta.width as f64).min(h as f64 / meta.height as f64);
        let tw = ((meta.width as f64 * fit).round() as i32).clamp(1, MAX_RENDER_EDGE);
        let th = ((meta.height as f64 * fit).round() as i32).clamp(1, MAX_RENDER_EDGE);
        Some((tw, th))
    }

    /// Makes sure the texture for the current position is shown or on its way.
    fn request_current_frame(&self) {
        let imp = self.imp();
        if !self.is_mapped() || imp.failed.get() {
            return;
        }
        let Some((w, h)) = self.target_size() else {
            return;
        };
        let frame = self.current_frame();
        if imp.shown.get() == Some((frame, w, h)) {
            return;
        }

        if imp.use_cache.get() && imp.cache_size.get() == (w, h) {
            let cached = imp.cache.borrow().get(&frame).cloned();
            if let Some(texture) = cached {
                imp.texture.replace(Some(texture));
                imp.shown.set(Some((frame, w, h)));
                self.queue_draw();
                return;
            }
        }
        // Keep at most one render outstanding; the next frame event re-checks.
        if imp.in_flight.get().is_some() {
            return;
        }
        imp.in_flight.set(Some((frame, w, h)));
        imp.in_flight_generation.set(imp.generation.get());
        send_command(Command::Render {
            id: imp.id.get(),
            frame,
            width: w,
            height: h,
        });
    }

    fn ensure_ticking(&self) {
        let imp = self.imp();
        if !imp.playing.get() || !self.is_mapped() || imp.meta.get().is_none() {
            return;
        }
        if imp.tick.borrow().is_some() {
            return;
        }
        imp.last_tick_us.set(None);
        let id = self.add_tick_callback(|obj, clock| obj.on_tick(clock.frame_time()));
        imp.tick.replace(Some(id));
    }

    fn on_tick(&self, now_us: i64) -> glib::ControlFlow {
        let imp = self.imp();
        let Some(meta) = imp.meta.get() else {
            imp.tick.take();
            return glib::ControlFlow::Break;
        };
        if !imp.playing.get() {
            imp.tick.take();
            imp.last_tick_us.set(None);
            return glib::ControlFlow::Break;
        }
        let last = imp.last_tick_us.replace(Some(now_us));
        // Cap the step so a stalled frame clock does not skip the animation ahead.
        let dt = last.map_or(0.0, |l| ((now_us - l).max(0) as f64 / 1e6).min(0.1));
        let mut position = imp.position.get() + dt * meta.frame_rate;
        let frames = meta.frames as f64;
        if position >= frames {
            if imp.looping.get() {
                position %= frames;
            } else {
                imp.position.set(frames - 1.0);
                self.request_current_frame();
                self.set_playing(false);
                imp.tick.take();
                imp.last_tick_us.set(None);
                return glib::ControlFlow::Break;
            }
        }
        imp.position.set(position);
        self.request_current_frame();
        glib::ControlFlow::Continue
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut encoder =
            flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    const TINY: &str = r#"{"v":"5.5.2","fr":60,"ip":0,"op":60,"w":512,"h":512,"layers":[]}"#;

    #[test]
    fn content_key_is_a_stable_sha256_prefix() {
        let id = content_key(b"abc");
        // The first 16 bytes of SHA-256 (whose "abc" vector `security` tests) as hex.
        let digest = crate::security::sha256(b"abc");
        let prefix: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(id, format!("apsis-{prefix}"));
        assert_eq!(id, content_key(b"abc"));
        assert_ne!(id, content_key(b"abd"));
        assert_eq!(id.len(), "apsis-".len() + 32);
    }

    #[test]
    fn accepts_tiny_document() {
        let (json, meta) = decode_tgs(&gzip(TINY.as_bytes())).unwrap();
        assert_eq!(json, TINY.as_bytes());
        assert_eq!(
            meta,
            Meta {
                width: 512,
                height: 512,
                frame_rate: 60.0,
                frames: 60
            }
        );
    }

    #[test]
    fn rejects_gzip_bomb() {
        let bomb = gzip(&vec![b' '; MAX_JSON_BYTES as usize + 1024]);
        assert!(bomb.len() < 64 * 1024);
        assert!(matches!(
            decode_tgs(&bomb),
            Err(LoadError::DecompressedTooLarge)
        ));
    }

    #[test]
    fn rejects_oversized_input() {
        let big = vec![0u8; MAX_COMPRESSED_BYTES as usize + 1];
        assert!(matches!(
            decode_tgs(&big),
            Err(LoadError::CompressedTooLarge)
        ));
    }

    #[test]
    fn rejects_non_gzip_and_malformed_json() {
        assert!(matches!(decode_tgs(TINY.as_bytes()), Err(LoadError::BadGzip)));
        assert!(matches!(
            decode_tgs(&gzip(b"{\"w\": 512, ")),
            Err(LoadError::BadJson(_))
        ));
        assert!(matches!(
            decode_tgs(&gzip(b"{\"w\":512}")),
            Err(LoadError::BadJson(_))
        ));
        assert!(matches!(
            decode_tgs(&gzip(b"{\"w\":512,\"h\":512,\"fr\":60,\"ip\":0,\"op\":6\0}")),
            Err(LoadError::BadJson(_))
        ));
    }

    #[test]
    fn rejects_absurd_parameters() {
        for doc in [
            r#"{"fr":60,"ip":0,"op":60,"w":100000,"h":512}"#,
            r#"{"fr":60,"ip":0,"op":60,"w":0,"h":512}"#,
            r#"{"fr":0,"ip":0,"op":60,"w":512,"h":512}"#,
            r#"{"fr":100000,"ip":0,"op":60,"w":512,"h":512}"#,
            r#"{"fr":60,"ip":0,"op":100000000,"w":512,"h":512}"#,
            r#"{"fr":60,"ip":60,"op":60,"w":512,"h":512}"#,
        ] {
            assert!(
                matches!(
                    decode_tgs(&gzip(doc.as_bytes())),
                    Err(LoadError::BadParameters(_))
                ),
                "{doc}"
            );
        }
    }

    /// Not a test: the renderer process of the tests below, see `RENDERER_ARGS`.
    #[test]
    #[ignore = "started by other tests"]
    fn renderer_process() {
        LottieAnimation::run_renderer();
    }

    /// A folder with files for one test, removed with it.
    struct Files(PathBuf);

    impl Files {
        fn new(test: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("apsis-lottie-{test}-{}", process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn add(&self, name: &str, json: &str) -> PathBuf {
            let path = self.0.join(name);
            std::fs::write(&path, gzip(json.as_bytes())).unwrap();
            path
        }
    }

    impl Drop for Files {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn renders_a_synthesized_file() {
        let files = Files::new("render");
        let path = files.add("tiny.tgs", TINY);
        let mut renderers = Renderers::default();
        assert_eq!(renderers.load(1, &path).unwrap().frames, 60);
        assert_eq!(renderers.render(1, &path, 0, 32, 32).unwrap().len(), 32 * 32 * 4);
    }

    #[test]
    fn animations_survive_the_end_of_the_renderer() {
        let files = Files::new("restart");
        let (first, second) = (files.add("1.tgs", TINY), files.add("2.tgs", TINY));
        let mut renderers = Renderers::default();
        let mut draw = |id, path: &Path| {
            let pixels = renderers.attempt(path, |r| r.render(id, path, 0, 8, 8)).unwrap();
            assert_eq!(pixels.len(), 8 * 8 * 4);
            let process = renderers.running.as_mut().unwrap();
            process.process.kill().unwrap();
        };
        draw(1, &first);
        draw(2, &second);
        draw(1, &first);
        assert!(renderers.refused.is_empty());
    }

    #[test]
    fn a_file_that_hangs_costs_only_itself() {
        let files = Files::new("hang");
        // Every fill draws every rectangle before it: minutes of work in a small file.
        let shape = |item: &str| vec![item; 7000].join(",");
        let hanging = TINY.replace(
            r#""layers":[]"#,
            &format!(
                r#""layers":[{{"ty":4,"ip":0,"op":60,"st":0,"sr":1,"ks":{{}},"shapes":[{{"ty":"gr","it":[{},{},{{"ty":"tr"}}]}}]}}]"#,
                shape(r#"{"ty":"rc","p":{"k":[256,256]},"s":{"k":[400,400]},"r":{"k":9}}"#),
                shape(r#"{"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}"#),
            ),
        );
        let (bad, good) = (files.add("bad.tgs", &hanging), files.add("good.tgs", TINY));
        let mut renderers = Renderers::default();
        let mut draw = |id, path: &Path| {
            renderers.attempt(path, |r| r.render(id, path, 0, 512, 512)).map(|p| p.len())
        };
        assert!(draw(2, &good).is_ok());
        assert!(matches!(draw(1, &bad), Err(LoadError::Renderer(_))));
        assert!(matches!(draw(1, &bad), Err(LoadError::Refused)));
        assert!(draw(2, &good).is_ok());
    }

    #[test]
    fn render_thread_caps_the_rlottie_pool() {
        // Looked up the way librlottie's reference resolves: the executable's export first.
        let sym = unsafe {
            libc::dlsym(libc::RTLD_DEFAULT, c"_ZNSt6thread20hardware_concurrencyEv".as_ptr())
        };
        assert_eq!(sym as usize, rlottie_hardware_concurrency as usize, "symbol not exported");
        let cpus = libstdcxx_hardware_concurrency();
        assert!(cpus >= 1);
        assert_eq!(rlottie_hardware_concurrency(), cpus);
        let on_render = std::thread::spawn(|| {
            ON_RENDER_THREAD.with(|t| t.set(true));
            rlottie_hardware_concurrency()
        })
        .join()
        .unwrap();
        assert_eq!(on_render, cpus.min(RLOTTIE_THREADS));
    }

    #[test]
    fn missing_file_is_an_error() {
        assert!(matches!(
            load_tgs(Path::new("/nonexistent/sticker.tgs")),
            Err(LoadError::Io(_))
        ));
    }
}
