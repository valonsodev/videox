//! Seek previews use their own decoder and the player's existing graphics output.
use anyhow::Result;
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use videox::{
    FrameLease, Player,
    thumbnail::{
        Cancellation, Precision, RequestId, ThumbnailDecoder, ThumbnailKey, ThumbnailRequest,
        ThumbnailWorker, Wake,
    },
};
use videox_wgpu::wgpu30::{Output, wgpu};
use zgui::{prelude::*, surface::SurfaceHandle, view::TimeoutHandle};

const REFINE_DELAY: Duration = Duration::from_millis(250);
const CACHE_SIZE: usize = 32;

type Texture = Arc<wgpu::Texture>;
type Cache = Arc<Mutex<VecDeque<(Key, Texture)>>>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Key {
    Original(ThumbnailKey),
    Sidecar(ThumbnailKey),
}

enum Image {
    Cached(Texture),
    Decoded(Option<Key>, FrameLease),
}

// Only look for a local sibling. Never derive a second network URL or forward credentials.
fn sidecar(source: &str) -> Option<PathBuf> {
    if source.contains("://") {
        return None;
    }
    let path = Path::new(source);
    let mut name = path.file_stem()?.to_owned();
    name.push("-previews.mkv");
    Some(path.with_file_name(name))
}

struct Session {
    worker: ThumbnailWorker<Image>,
    cache: Cache,
    warmup: RequestId,
    displayed: Weak<wgpu::Texture>,
}

impl Session {
    fn start(
        mut decoder: ThumbnailDecoder,
        mut candidate: Option<PathBuf>,
        wake: Wake,
    ) -> Result<Self> {
        let cache = Cache::default();
        let lookup = cache.clone();
        let mut track = None;
        let mut worker = ThumbnailWorker::with_provider(wake, move |request, cancel| {
            if let Some(path) = candidate.take().filter(|p| p.is_file()) {
                track = Some(ThumbnailDecoder::new(path));
            }
            if request.precision == Precision::Fast
                && let Some(preview) = &mut track
            {
                match resolve(preview, request, cancel, &lookup, Key::Sidecar) {
                    Ok(image) => return Ok(image),
                    Err(e) if cancel.is_cancelled() => return Err(e),
                    Err(e) => {
                        eprintln!("Preview track unavailable, using original video: {e:#}");
                        track = None;
                    }
                }
            }
            resolve(&mut decoder, request, cancel, &lookup, Key::Original)
        })?;
        // A regular request warms the codec and renderer off the UI thread.
        let warmup = worker.request(ThumbnailRequest::default())?;
        Ok(Self {
            worker,
            cache,
            warmup,
            displayed: Weak::new(),
        })
    }

    fn import(&self, image: Image, output: &Output) -> Result<Texture> {
        let (key, frame) = match image {
            Image::Cached(texture) => return Ok(texture),
            Image::Decoded(key, frame) => (key, frame),
        };
        // Keep host queue submissions on the same thread as the main video.
        let texture = Arc::new(output.texture(frame)?);
        if let Some(key) = key {
            let mut cache = self.cache.lock().unwrap();
            cache.retain(|(k, _)| *k != key);
            cache.push_back((key, texture.clone()));
            if cache.len() > CACHE_SIZE {
                cache.pop_front();
            }
        }
        Ok(texture)
    }
}

fn resolve(
    decoder: &mut ThumbnailDecoder,
    request: ThumbnailRequest,
    cancel: &Cancellation,
    cache: &Cache,
    origin: fn(ThumbnailKey) -> Key,
) -> std::result::Result<Image, videox::Error> {
    let prepared = decoder.prepare_with_cancel(request, cancel)?;
    let key = prepared.key().map(origin);
    if let Some(key) = key {
        let mut entries = cache.lock().unwrap();
        if let Some(index) = entries.iter().position(|(k, _)| *k == key) {
            let entry = entries.remove(index).unwrap();
            let texture = entry.1.clone();
            entries.push_back(entry);
            return Ok(Image::Cached(texture));
        }
    }
    Ok(Image::Decoded(key, prepared.render()?))
}

struct State {
    candidate: Option<PathBuf>,
    video: Option<videox::VideoTrackId>,
    wake: Wake,
    session: Option<Session>,
    timers: Option<Timers>,
    refine: Option<TimeoutHandle>,
}

#[derive(Clone, Copy)]
pub(super) struct Preview {
    state: StoredValue<State, LocalStorage>,
    pub hover: RwSignal<Option<(f64, f64)>>,
    pub size: RwSignal<Option<(u32, u32)>>,
    pub surface: StoredValue<SurfaceHandle, LocalStorage>,
}

impl Preview {
    pub fn new(source: &str, wake: Wake) -> Self {
        Self {
            state: StoredValue::new_local(State {
                candidate: sidecar(source),
                video: None,
                wake,
                session: None,
                timers: Timers::current(),
                refine: None,
            }),
            hover: RwSignal::new(None),
            size: RwSignal::new(None),
            surface: StoredValue::new_local(SurfaceHandle::new(Default::default())),
        }
    }

    pub fn reset(self, source: Option<&str>) {
        self.hide();
        self.state.update_value(|state| {
            if let Some(source) = source {
                state.candidate = sidecar(source);
            }
            state.video = None;
            state.session = None;
        });
    }

    pub fn hide(self) {
        self.hover.set(None);
        self.size.set(None);
        self.state.update_value(|state| {
            state.refine = None;
            if let Some(session) = &mut state.session {
                session.worker.cancel();
                session.displayed = Weak::new();
            }
        });
    }

    pub fn show(self, fraction: f64, seconds: f64) {
        if self.hover.get_untracked() == Some((fraction, seconds)) {
            return;
        }
        self.hover.set(Some((fraction, seconds)));
        self.request(Duration::from_secs_f64(seconds));
    }

    fn request(self, position: Duration) {
        let request = ThumbnailRequest::at(position);
        self.state.update_value(|state| {
            let Some(session) = &mut state.session else {
                return;
            };
            if let Err(e) = session.worker.request(request) {
                eprintln!("Thumbnail request failed: {e:#}");
                return;
            }
            state.refine = state.timers.as_ref().map(|timers| {
                timers.set_timeout(REFINE_DELAY, move || {
                    self.state.try_update_value(|state| {
                        if let Some(session) = &mut state.session {
                            let _ = session.worker.request(request.accurate());
                        }
                    });
                })
            });
        });
    }

    pub fn poll(self, player: &Player, output: &Output) {
        let video = player.selection().video;
        if self.state.with_value(|s| s.video) != Some(video) {
            self.size.set(None);
            self.state.update_value(|state| {
                state.refine = None;
                state.video = Some(video);
                state.session = None;
                if player.info().seekable && player.info().duration.is_some() {
                    match Session::start(
                        player.thumbnail_decoder(),
                        state.candidate.clone(),
                        state.wake.clone(),
                    ) {
                        Ok(session) => state.session = Some(session),
                        Err(e) => eprintln!("Cannot start thumbnail worker: {e:#}"),
                    }
                }
            });
            if let Some((_, seconds)) = self.hover.get_untracked() {
                self.request(Duration::from_secs_f64(seconds));
            }
        }
        self.state.update_value(|state| {
            let Some(session) = &mut state.session else {
                return;
            };
            let Some(done) = session.worker.poll() else {
                return;
            };
            let current = self
                .hover
                .get_untracked()
                .map(|(_, t)| videox::Timestamp::from(Duration::from_secs_f64(t)));
            let exact = done.request.precision == Precision::Accurate;
            if exact && current != Some(done.request.position) {
                return;
            }
            let texture = match done
                .result
                .map_err(anyhow::Error::from)
                .and_then(|image| session.import(image, output))
            {
                Ok(texture) => texture,
                Err(e) => {
                    eprintln!("Thumbnail failed: {e:#}");
                    return;
                }
            };
            // Fast work may complete while the pointer is moving. Keep showing
            // progress, but never flash a speculative startup frame on hover.
            if current.is_none()
                || (done.id == session.warmup && current != Some(done.request.position))
            {
                return;
            }
            let displayed = Arc::downgrade(&texture);
            if session.displayed.ptr_eq(&displayed) {
                return;
            }
            session.displayed = displayed;
            let size = Some((texture.width(), texture.height()));
            self.surface.with_value(|surface| surface.present(texture));
            if self.size.get_untracked() != size {
                self.size.set(size);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{rc::Rc, sync::mpsc};
    use zgui::reactive::{Mounted, install};
    use zgui_view::{HostHandle, provide_host, stub::StubHost};

    #[test]
    fn only_local_paths_get_sidecars() {
        assert_eq!(sidecar("dir/a.b.mp4"), Some("dir/a.b-previews.mkv".into()));
        assert!(sidecar("https://example.com/a.mp4?token=abc").is_none());
    }

    #[test]
    #[ignore = "generate ../../fixtures with cargo xtask fixtures"]
    fn sidecar_serves_fast_requests_and_refines_from_the_video() {
        let (tx, rx) = mpsc::channel();
        let mut session = Session::start(
            ThumbnailDecoder::new("../../fixtures/thumbnail.mp4"),
            Some("../../fixtures/thumbnail-preview.mkv".into()),
            Arc::new(move || {
                let _ = tx.send(());
            }),
        )
        .unwrap();
        let mut receive = |request| {
            if let Some(request) = request {
                session.worker.request(request).unwrap();
            }
            rx.recv_timeout(Duration::from_secs(5)).unwrap();
            session.worker.poll().unwrap().result.unwrap()
        };
        assert!(matches!(
            receive(None),
            Image::Decoded(Some(Key::Sidecar(_)), _)
        ));
        let target = ThumbnailRequest::at(Duration::from_millis(1500));
        let Image::Decoded(Some(Key::Sidecar(_)), fast) = receive(Some(target)) else {
            panic!("expected preview track")
        };
        assert_eq!(fast.pts, 1_000_000);
        let Image::Decoded(None, accurate) = receive(Some(target.accurate())) else {
            panic!("expected original video")
        };
        assert_eq!(accurate.pts, 1_500_000);
    }

    #[test]
    #[ignore = "generate ../../fixtures with cargo xtask fixtures"]
    fn hover_reuses_textures_refines_and_cancels_without_seeking() {
        install().unwrap();
        let host = Rc::new(StubHost::default());
        let root = Mounted::new();
        let (tx, rx) = mpsc::channel();
        let file = "../../fixtures/thumbnail.mp4";
        let player = Player::builder(file).audio(false).open().unwrap();
        let (device, queue) = wgpu::Device::noop(&Default::default());
        let output = Output::attach(&device, &queue);
        let preview = root.with(|| {
            provide_host(HostHandle::from_rc(host.clone()));
            Preview::new(
                file,
                Arc::new(move || {
                    let _ = tx.send(());
                }),
            )
        });
        let finish = || {
            rx.recv_timeout(Duration::from_secs(5)).unwrap();
            preview.poll(&player, &output);
        };
        let displayed = || {
            preview
                .state
                .with_value(|s| s.session.as_ref().unwrap().displayed.upgrade().unwrap())
        };
        preview.poll(&player, &output);
        finish();
        assert_eq!(preview.size.get_untracked(), None);
        preview.show(0.3, 1.2);
        finish();
        assert_eq!(preview.size.get_untracked(), Some((240, 135)));
        let first = displayed();
        host.advance(Duration::from_millis(200));
        preview.show(0.4, 1.6);
        finish();
        assert!(Arc::ptr_eq(&first, &displayed()));
        host.advance(Duration::from_millis(100));
        assert_eq!(host.live_timers(), 1);
        assert!(rx.try_recv().is_err());
        host.advance(Duration::from_millis(150));
        finish();
        assert!(!Arc::ptr_eq(&first, &displayed()));
        assert_eq!(player.position(), videox::Timestamp::ZERO);
        assert!(!player.playing());

        preview.show(0.35, 1.4);
        finish();
        assert!(Arc::ptr_eq(&first, &displayed()));
        preview.hide();
        assert_eq!(host.live_timers(), 0);
        host.advance(REFINE_DELAY);
        assert!(rx.try_recv().is_err());
        assert_eq!(preview.hover.get_untracked(), None);
        assert_eq!(preview.size.get_untracked(), None);
        preview.reset(Some(file));
        assert!(preview.state.with_value(|s| s.session.is_none()));
        root.unmount();
    }
}
