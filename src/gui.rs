//! egui window, "instrument panel" layout: header with mark, path row, component
//! tiles, one Install button, progress, log.

use crate::diagnose;
use crate::feeder_cfg::{self, FeederKnobs};
use crate::game::{self, GameStatus};
use crate::installer::{self, Engine, StepState};
use crate::library::{self, Game, Store};
use crate::logo;
use crate::net;
use crate::quality_preset::QualityChoice;
use crate::renodx;
use crate::reshade_ini;
use crate::settings::Settings;
use crate::setup;
use crate::text;
use crate::theme::{self as t};
use crate::update;
use eframe::egui::{
    self, Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, Stroke, StrokeKind, Vec2,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::thread;

#[derive(Clone)]
enum UpdateState {
    Idle,
    Available(update::Available),
    Downloading(u8, String),
    Restarting,
    Failed(String),
}

enum Msg {
    Progress(u8, String),
    Log(LogLine),
    Finished(Result<String, String>),
}

#[derive(Clone)]
enum LogLine {
    Step(String),
    Ok(String),
    Fail(String),
    Plain(String),
}

pub struct App {
    exe_text: String,
    status: Option<Result<GameStatus, String>>,
    running: bool,
    progress: u8,
    progress_msg: String,
    log: Vec<LogLine>,
    rx: Option<Receiver<Msg>>,
    confirm_remove: bool,
    last_error: Option<String>,
    candidates: Vec<PathBuf>,
    resolved_exe: Option<PathBuf>,
    engine: Engine,
    update: UpdateState,
    update_rx: Option<Receiver<UpdateState>>,
    skipped_version: String,
    /// A card whose install just finished and whose state has to be re-read.
    pending_refresh: Option<usize>,
    /// Games waiting for "Update all": started one at a time, each when the
    /// previous install has finished.
    update_queue: Vec<usize>,
    /// The log of each game's last run, so "Update all" does not leave every
    /// game showing only the log of the last one updated.
    game_logs: HashMap<PathBuf, Vec<LogLine>>,
    /// The card being installed from the Games page, so the progress is shown
    /// where the user started it instead of throwing them onto another page.
    updating: Option<usize>,
    /// One refreshed card, after its install finished.
    meta_one_rx: Option<Receiver<(usize, GameMeta)>>,
    /// The user pressed "Check for updates": the answer is worth showing even
    /// when it is "nothing new", which a background check never says.
    checked_manually: bool,
    /// When the last update check ran. The check used to happen once, at
    /// startup, so a release published while the window was open was never
    /// noticed -- the tool sat there saying it was current for days.
    last_update_check: std::time::Instant,
    /// "Also install the RenoDX HDR mod" checkbox.
    renodx_on: bool,
    /// OptiScaler route: fraction of the frame the DLSS 5 model works at.
    /// Its cost falls with the square of this, so it is the biggest fps lever
    /// on that route. 1.0 = full size.
    working_scale: f32,
    /// ReShade engine: run the experimental neural-upstream consumer instead of
    /// the stable RenoDX DLSS 5 add-on.
    upstream_on: bool,
    /// neural-upstream strength preset to write into ReShade.ini before the
    /// game starts (#68). 3 = Reference, the add-on's own default.
    upstream_preset: u8,
    /// OptiScaler route: install wilsjo2's pre-SR multipass fork instead of
    /// Dagherbou's build (#72).
    opti_presr: bool,
    /// RTX 20/30 multi-frame generation on the OptiScaler route: ShyVortex's
    /// build with the Turing/Ampere unlock. Read back from the manifest's
    /// repo line, so it follows the folder like the RTX 40 tick.
    ampere_mfg: bool,
    /// ReShade route: pin the classic DLSS 5 add-on build, which the Feeder's
    /// host measured to work on NVIDIA 616.64 where the current one faults (#69).
    renodx_classic: bool,
    /// Ask for the newest DLSS 5 add-on build instead of the default 4.70.
    /// Pin the DLSS 5 add-on at 4.70 (the steady build, with Enable Upscaling).
    renodx_steady: bool,
    /// Which neural consumer on the ReShade route when Advanced is open.
    consumer: installer::Consumer,
    /// The Advanced section is open: what it shows is what gets installed.
    /// Closed, the setup picker decides.
    advanced: bool,
    /// OptiScaler route, RTX 40 only: the fork's built-in MFG unlock (#83).
    ada_mfg: bool,
    /// The engine that was picked before an "only" MFG tick, put back when
    /// it is unticked.
    engine_before_mfg: Option<Engine>,
    /// Universal RTXMFG beside the DLSS 5 setup (not alone).
    rtxmfg_with: bool,
    /// OptiScaler route, D3D12, any RTX: FSR 3.1 frame generation (2X).
    opti_fg: bool,
    renodx: RenodxLookup,
    renodx_rx: Option<Receiver<RenodxLookup>>,
    /// Exe the current lookup belongs to, so a refresh does not re-fetch.
    renodx_for: Option<PathBuf>,
    page: Page,
    games: Vec<Game>,
    scanning: bool,
    scan_rx: Option<Receiver<Vec<Game>>>,
    /// Per game: decoded poster texture, or `None` once decoding failed.
    posters: HashMap<usize, Option<egui::TextureHandle>>,
    poster_rx: Option<Receiver<(usize, Option<egui::ColorImage>)>>,
    meta: HashMap<usize, GameMeta>,
    meta_rx: Option<Receiver<(usize, GameMeta)>>,
    search: String,
    /// Official store marks (Simple Icons, CC0), white on transparent, tinted at paint time.
    store_icons: HashMap<Store, egui::TextureHandle>,
    kofi_icon: Option<egui::TextureHandle>,
    /// Global defaults from settings.json.
    settings: Settings,
    /// Offline Feeder knobs for the selected game (None = not loaded / not installed).
    knobs: Option<FeederKnobs>,
    knobs_err: Option<String>,
    knobs_dirty: bool,
    /// Collapsed install log shows a one-line summary.
    log_expanded: bool,
    /// First-run tip dismissed (also persisted in eframe storage / settings).
    tip_dismissed: bool,
}

pub const KOFI_URL: &str = "https://ko-fi.com/kindiboy";
/// Ko-fi's brand red.
const KOFI_RED: Color32 = Color32::from_rgb(0xff, 0x5e, 0x5b);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Games,
    Setup,
    Settings,
    About,
}

/// What a poster card asked for this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum CardAction {
    #[default]
    None,
    /// Left click: open the game on the Setup page.
    Open,
    /// Install / Update / Re-install from the card (or context menu).
    Update,
    /// Right click ▸ Forget: drop a hand-added game from the list.
    Forget,
}

/// What the tool knows about an installed game without touching it.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct GameMeta {
    api: String,
    /// Game ships its own DLSS (Mode::Native).
    has_dlss: bool,
    /// Feeder / Native / Opti path label.
    engine_path: String,
    addon: bool,
    ready: bool,
    /// This tool installed into that folder.
    installed: bool,
    /// Components this tool placed that upstream has since moved past.
    stale: Vec<String>,
    rt_likely: bool,
    unreal_likely: bool,
    unity_likely: bool,
    re_engine: bool,
    shaders_missing: bool,
    wrong_folder: Option<String>,
    /// Canonical Shipping (or best) exe.
    exe: PathBuf,
}

fn meta_from_status(st: &GameStatus, latest: &installer::Latest) -> GameMeta {
    let dir = st.game_dir();
    GameMeta {
        api: match st.api {
            game::Api::Vulkan => "Vulkan",
            game::Api::Dx9 => "DirectX 9",
            game::Api::Dx10 => "DirectX 10",
            game::Api::Dx11 => "DirectX 11",
            game::Api::Dx12 => "DirectX 12",
            game::Api::Unknown => "DirectX 12?",
        }
        .into(),
        has_dlss: st.mode == game::Mode::Native,
        engine_path: if st.opti {
            "Opti"
        } else if st.mode == game::Mode::Native {
            "Native"
        } else {
            "Feeder"
        }
        .into(),
        addon: st.dlss5_addon || st.opti,
        ready: st.complete(),
        installed: game::installed_by_tool(dir),
        stale: setup::stale(st, latest),
        rt_likely: st.rt_likely,
        unreal_likely: st.unreal_likely,
        unity_likely: st.unity_likely,
        re_engine: st.re_engine,
        // Only where the tool put ReShade in for the Feeder, which needs the
        // shaders; a game with its own DLSS runs the add-on with none (the
        // Home tab saying "no effect files" is normal there), and RTXMFG,
        // OptiScaler and the MFG add-on alone have no shaders to miss.
        shaders_missing: st.mode == game::Mode::Feeder
            && st.reshade
            && !st.opti
            && !st.mfg_only
            && game::installed_by_tool(dir)
            && game::shaders_missing(dir),
        wrong_folder: game::install_folder_mismatch(&st.exe),
        exe: st.exe.clone(),
    }
}

/// Last known state of every game, kept on disk so the cards (above all
/// "Installed by this tool") show the moment the window opens instead of after
/// a full re-inspection of the library.
fn meta_cache_path() -> PathBuf {
    library::poster_cache_dir().with_file_name("library-cache.json")
}

fn cache_key(dir: &Path) -> String {
    dir.to_string_lossy().to_ascii_lowercase()
}

fn load_meta_cache() -> HashMap<String, GameMeta> {
    std::fs::read_to_string(meta_cache_path())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn save_meta_cache(m: &HashMap<String, GameMeta>) {
    let p = meta_cache_path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(t) = serde_json::to_string(m) {
        let _ = std::fs::write(p, t);
    }
}

#[derive(Debug, Clone)]
enum RenodxLookup {
    Idle,
    Pending,
    Found(renodx::Mod),
    NotFound,
    Failed(String),
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        t::install(&cc.egui_ctx);
        logo::set_taskbar_icon(cc);
        let exe_text = cc
            .storage
            .and_then(|s| s.get_string("exe"))
            .unwrap_or_default();
        let mut app = App {
            exe_text,
            status: None,
            running: false,
            progress: 0,
            progress_msg: String::new(),
            log: Vec::new(),
            rx: None,
            confirm_remove: false,
            last_error: None,
            candidates: Vec::new(),
            resolved_exe: None,
            engine: Engine::default(),
            update: UpdateState::Idle,
            update_rx: None,
            renodx_on: false,
            working_scale: 1.0,
            upstream_on: false,
            upstream_preset: 3,
            opti_presr: false,
            ampere_mfg: false,
            renodx_classic: false,
            renodx_steady: false,
            consumer: installer::Consumer::Dlss5,
            advanced: false,
            ada_mfg: false,
            engine_before_mfg: None,
            game_logs: HashMap::new(),
            rtxmfg_with: false,
            opti_fg: false,
            renodx: RenodxLookup::Idle,
            renodx_rx: None,
            renodx_for: None,
            page: Page::Games,
            games: Vec::new(),
            scanning: false,
            scan_rx: None,
            posters: HashMap::new(),
            poster_rx: None,
            meta: HashMap::new(),
            meta_rx: None,
            search: String::new(),
            store_icons: HashMap::new(),
            kofi_icon: None,
            updating: None,
            update_queue: Vec::new(),
            pending_refresh: None,
            meta_one_rx: None,
            checked_manually: false,
            last_update_check: std::time::Instant::now(),
            skipped_version: cc
                .storage
                .and_then(|s| s.get_string("skip_version"))
                .unwrap_or_default(),
            settings: Settings::load(),
            knobs: None,
            knobs_err: None,
            knobs_dirty: false,
            log_expanded: true,
            tip_dismissed: cc
                .storage
                .and_then(|s| s.get_string("tip_dismissed"))
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false),
        };
        app.refresh();
        if app.resolved_exe.is_some() {
            app.page = Page::Setup;
        }
        app.start_update_check();
        app.start_scan(&cc.egui_ctx);
        app
    }

    fn exe(&self) -> Option<PathBuf> {
        self.resolved_exe.clone()
    }

    fn input_path(&self) -> PathBuf {
        PathBuf::from(self.exe_text.trim().trim_matches('"'))
    }

    /// Text box accepts an exe or a game folder; a folder is resolved to its game exe.
    fn refresh(&mut self) {
        let input = self.input_path();
        let prev = self.resolved_exe.take();
        self.candidates.clear();
        if input.as_os_str().is_empty() {
            self.status = None;
            return;
        }
        match game::resolve_target(&input) {
            Ok((exe, cands)) => {
                self.resolved_exe = Some(match prev {
                    Some(p) if cands.len() > 1 && cands.contains(&p) => p,
                    _ => exe,
                });
                self.candidates = cands;
            }
            Err(e) => {
                self.status = Some(Err(format!("{e:#}")));
                return;
            }
        }
        self.inspect_resolved();
    }

    /// The API / DLSS-path dropdowns belong to the game: set them from what
    /// was saved for this exe, and clear them when it has nothing saved, so
    /// one game's forced choice never leaks into the next (#137).
    fn apply_saved_overrides(&self) {
        let o = self
            .resolved_exe
            .as_ref()
            .map(|e| self.settings.game_override(e))
            .unwrap_or_default();
        match o.api.as_deref() {
            Some(v) => std::env::set_var(game::API_ENV, v),
            None => std::env::remove_var(game::API_ENV),
        }
        match o.mode.as_deref() {
            Some(v) => std::env::set_var(game::MODE_ENV, v),
            None => std::env::remove_var(game::MODE_ENV),
        }
    }

    /// Save the dropdowns as they stand for the open game.
    fn save_overrides(&mut self) {
        let Some(exe) = self.resolved_exe.clone() else {
            return;
        };
        let o = crate::settings::GameOverride {
            api: std::env::var(game::API_ENV).ok().filter(|v| !v.is_empty()),
            mode: std::env::var(game::MODE_ENV).ok().filter(|v| !v.is_empty()),
        };
        self.settings.set_game_override(&exe, o);
        let _ = self.settings.save();
    }

    fn inspect_resolved(&mut self) {
        if self.resolved_exe != self.renodx_for {
            self.apply_saved_overrides();
        }
        self.status = self
            .resolved_exe
            .as_ref()
            .map(|p| game::inspect(p).map_err(|e| format!("{e:#}")));
        if self.resolved_exe != self.renodx_for {
            self.renodx_for = self.resolved_exe.clone();
            self.renodx_on = false;
            self.load_game_options();
            self.sync_setup(true);
            self.start_renodx_lookup();
        } else if !self.advanced {
            self.sync_setup(false);
        }
        self.reload_knobs_and_perf();
    }

    /// Put the setup controls where this game is: the picker's setup, or,
    /// for a setup picked by hand, what is installed. `first` is a newly
    /// opened game, which also decides whether Advanced opens; afterwards
    /// (after an install, or when Advanced closes) only the picker's setup is
    /// re-read, so the tiles and the Advanced controls never lag behind what
    /// Install will do.
    /// The per-game options that live in the game's own folder: the MFG
    /// add-on, OptiScaler's build, frame generation and model resolution. Read
    /// on a game change and when Advanced closes, so nothing ticked for one
    /// game, or left in Advanced, carries into an automatic install.
    fn load_game_options(&mut self) {
        // The MFG tick belongs to the game, not to the session: a game that
        // already has the add-on comes back ticked, so re-running Install
        // does not silently drop it (#83). Remove takes the file away, and
        // the tick follows it.
        self.ada_mfg = matches!(&self.status, Some(Ok(s)) if s.mfg);
        self.rtxmfg_with = matches!(&self.status, Some(Ok(s)) if s.rtxmfg_with);
        self.ampere_mfg = self
            .status
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .and_then(|s| std::fs::read_to_string(s.game_dir().join(game::OPTI_MANIFEST)).ok())
            .is_some_and(|m| {
                m.lines()
                    .any(|l| l.trim() == format!("# repo {}", installer::OPTI_UNLOCKED_REPO))
            });
        // OptiScaler's per-game choices come from that game's folder, not
        // from whatever game was open before: the pre-SR build from the
        // manifest's repo line, frame generation and the model resolution
        // from its OptiScaler.ini.
        let st = self.status.as_ref().and_then(|r| r.as_ref().ok()).cloned();
        let manifest = st
            .as_ref()
            .and_then(|s| std::fs::read_to_string(s.game_dir().join(game::OPTI_MANIFEST)).ok())
            .unwrap_or_default();
        self.opti_presr = manifest
            .lines()
            .any(|l| l.trim() == format!("# repo {}", installer::OPTI_PRESR_REPO));
        let ini = st
            .as_ref()
            .and_then(|s| std::fs::read_to_string(s.game_dir().join(installer::OPTI_INI)).ok())
            .unwrap_or_default();
        self.opti_fg = installer::ini_value(&ini, "FrameGen", "Enabled")
            .is_some_and(|v| v.eq_ignore_ascii_case("true"))
            && installer::ini_value(&ini, "FrameGen", "FGOutput")
                .is_some_and(|v| v.eq_ignore_ascii_case("fsrfg"));
        // Model resolution: what the game already runs at, else 75% on
        // RTX 20/30 (the full-size pass costs them the most frame time and
        // input latency, #112), except on the pre-SR and RTX 20/30 builds,
        // which flicker below 100%.
        let recorded = installer::ini_value(&ini, "DlssNr", "WorkingScale")
            .and_then(|v| v.parse::<f32>().ok())
            .filter(|v| (0.25..=2.0).contains(v));
        let tier = st.as_ref().and_then(|s| s.gpu.as_ref().map(|(_, t)| *t));
        self.working_scale = match recorded {
            Some(v) => v,
            None if tier == Some(crate::gpu::Tier::Rtx2030)
                && !self.opti_presr
                && !self.ampere_mfg =>
            {
                0.75
            }
            None => 1.0,
        };
    }

    fn sync_setup(&mut self, first: bool) {
        let Some(st) = self.status.as_ref().and_then(|r| r.as_ref().ok()).cloned() else {
            return;
        };
        // The build ticks come back the way the last Install left them (#101).
        let tag = std::fs::read_to_string(st.consumer_dir().join(game::DLSS5_ADDON_MARKER))
            .ok()
            .map(|t| t.trim().to_owned());
        if setup::hand_chosen(&st) {
            self.advanced = true;
            self.upstream_on = st.upstream;
            self.consumer = installer::Consumer::Dlss5;
            self.engine = if st.mfg_only {
                Engine::MfgAddon
            } else if st.rtxmfg {
                Engine::Mfg
            } else if st.opti {
                Engine::Opti
            } else if st.aio {
                Engine::Aio
            } else {
                Engine::ReShade
            };
            self.renodx_classic = tag.as_deref() == Some(installer::RENODX_CLASSIC_TAG);
            self.renodx_steady = tag.as_deref() == Some(installer::RENODX_STEADY_TAG);
        } else if let Some(p) = setup::current(&st) {
            if first {
                self.advanced = self.settings.advanced_open;
            }
            self.engine = p.engine;
            self.consumer = p.consumer;
            self.upstream_on = false;
            self.renodx_classic = p.addon_tag == Some(installer::RENODX_CLASSIC_TAG);
            self.renodx_steady = p.addon_tag == Some(installer::RENODX_STEADY_TAG);
        } else if first {
            // Nothing on the ladder fits (a Vulkan game with no DLSS of its
            // own): nothing from the previous game carries over.
            self.advanced = self.settings.advanced_open;
            self.engine = Engine::ReShade;
            self.upstream_on = false;
            self.consumer = installer::Consumer::Dlss5;
            self.renodx_classic = false;
            self.renodx_steady = false;
        }
    }

    fn reload_knobs_and_perf(&mut self) {
        self.knobs = None;
        self.knobs_err = None;
        self.knobs_dirty = false;
        let Some(exe) = self.resolved_exe.clone() else {
            return;
        };
        let Some(dir) = exe.parent().map(|p| p.to_path_buf()) else {
            return;
        };
        match feeder_cfg::load(&dir) {
            Ok(k) => {
                self.knobs = Some(k);
            }
            Err(e) => self.knobs_err = Some(format!("{e:#}")),
        }
    }

    fn apply_settings_to_game(&mut self) {
        let Some(exe) = self.exe() else { return };
        let Some(dir) = exe.parent().map(|p| p.to_path_buf()) else {
            return;
        };
        let s = &self.settings;
        let mut k = self.knobs.clone().unwrap_or_default();
        if let Some(v) = s.knobs.work_resolution {
            k.work_resolution = v;
        }
        if let Some(v) = s.knobs.ofa_enabled {
            k.ofa_enabled = v;
        }
        if let Some(v) = s.knobs.ofa_grid {
            k.ofa_grid = v;
        }
        if let Some(v) = s.knobs.reset_mode {
            k.reset_mode = v;
        }
        if let Some(v) = s.knobs.light_stab {
            k.light_stab = v;
        }
        if let Some(v) = s.knobs.engine_velocity {
            k.engine_velocity = v;
        }
        k.evaluate_stride = s.overlay.evaluate_stride;
        k.log_detail = s.overlay.log_detail;
        match feeder_cfg::save(&dir, &k) {
            Ok(()) => {
                self.knobs = Some(k);
                self.knobs_err = None;
                self.knobs_dirty = false;
                self.log
                    .push(LogLine::Ok("Applied Settings defaults to this game".into()));
            }
            Err(e) => self.knobs_err = Some(format!("{e:#}")),
        }
    }

    fn start_renodx_lookup(&mut self) {
        let Some(exe) = self.exe() else {
            self.renodx = RenodxLookup::Idle;
            return;
        };
        let (tx, rx) = channel::<RenodxLookup>();
        self.renodx_rx = Some(rx);
        self.renodx = RenodxLookup::Pending;
        thread::spawn(move || {
            let r = match net::client().and_then(|c| renodx::lookup(&c, &exe)) {
                Ok(Some(m)) => RenodxLookup::Found(m),
                Ok(None) => RenodxLookup::NotFound,
                Err(e) => RenodxLookup::Failed(format!("{e:#}")),
            };
            let _ = tx.send(r);
        });
    }

    fn pump_renodx(&mut self) {
        let Some(rx) = &self.renodx_rx else { return };
        if let Ok(r) = rx.try_recv() {
            self.renodx = r;
            self.renodx_rx = None;
        }
    }

    fn start(&mut self, remove: Option<bool>) {
        self.start_with(remove, None);
    }

    /// "Try the next setup": one rung down this game's ladder. A change of
    /// engine takes the old one out first, since both load as dxgi.dll.
    fn try_next_setup(&mut self) {
        self.step_setup(true);
    }

    /// One rung back, for a "Not working?" press that went too far (#137).
    fn try_previous_setup(&mut self) {
        self.step_setup(false);
    }

    fn step_setup(&mut self, forward: bool) {
        let Some(st) = self.status.as_ref().and_then(|r| r.as_ref().ok()) else {
            return;
        };
        let Some((n, next)) = (if forward {
            setup::next(st)
        } else {
            setup::previous(st)
        }) else {
            return;
        };
        let switch = setup::current(st).map(|c| c.engine) != Some(next.engine);
        if switch {
            // Taking ReShade out would strip add-ons this tool did not put
            // there, and OptiScaler cannot go in beside ReShade: say so first,
            // before anything is removed.
            let foreign = installer::foreign_addons(st.game_dir());
            if !foreign.is_empty() {
                self.last_error = Some(format!(
                    "The next setup is {}, a different engine, and switching takes ReShade out of this game, but it has ReShade add-ons this tool did not install ({}). Remove those by hand first, or choose a setup under Show advanced options.",
                    setup::label(&next),
                    foreign.join(", ")
                ));
                return;
            }
        }
        let _ = n;
        self.advanced = false;
        self.start_with(None, Some((next, switch)));
    }

    fn start_with(&mut self, remove: Option<bool>, forced: Option<(setup::Setup, bool)>) {
        let Some(exe) = self.exe() else { return };
        let mut engine = self.engine;
        let st = self.status.as_ref().and_then(|r| r.as_ref().ok()).cloned();
        let mut with_renodx = self.renodx_on;
        let mut upstream = self.upstream_on;
        // Advanced closed: the picker's setup. Open: what the controls say.
        let mut switch_engine = false;
        std::env::set_var(
            installer::WORKING_SCALE_ENV,
            format!("{:.2}", self.working_scale),
        );
        if self.opti_presr {
            std::env::set_var(installer::OPTI_SOURCE_ENV, "presr");
        } else {
            std::env::remove_var(installer::OPTI_SOURCE_ENV);
        }
        if self.ampere_mfg {
            std::env::set_var(installer::AMPERE_MFG_ENV, "1");
        } else {
            std::env::remove_var(installer::AMPERE_MFG_ENV);
        }
        let manual_tag = if self.renodx_classic {
            Some(installer::RENODX_CLASSIC_TAG)
        } else if self.renodx_steady {
            Some(installer::RENODX_STEADY_TAG)
        } else {
            None
        };
        match (&forced, &st) {
            (Some((s, sw)), _) => {
                engine = setup::apply(s, true);
                upstream = false;
                switch_engine = *sw;
            }
            (None, Some(g)) if remove.is_none() && !self.advanced => match setup::current(g) {
                Some(s) => {
                    engine = setup::apply(&s, true);
                    upstream = false;
                }
                // Nothing on the ladder fits: install nothing the previous
                // game's choice would have picked.
                None => setup::clear(),
            },
            _ => {
                // Chosen by hand under Advanced: a build tick is the user's pin.
                setup::apply(
                    &setup::Setup {
                        engine,
                        consumer: self.consumer,
                        addon_tag: manual_tag,
                    },
                    false,
                );
            }
        }
        // A switch takes the RenoDX HDR mod out with everything else; put it
        // back on the new setup when it was there. Only then: re-running the
        // mod step on every Install would fail the install whenever the mod
        // lookup does.
        if switch_engine && st.as_ref().is_some_and(|g| g.renodx_mod.is_some()) {
            with_renodx = true;
        }
        if self.settings.reshade_newest {
            std::env::set_var(installer::RESHADE_ENV, "latest");
        } else {
            std::env::remove_var(installer::RESHADE_ENV);
        }
        if self.settings.renodx_stable_only {
            std::env::set_var(installer::RENODX_STABLE_ENV, "1");
        } else {
            std::env::remove_var(installer::RENODX_STABLE_ENV);
        }
        if self.rtxmfg_with && !matches!(engine, Engine::Mfg | Engine::MfgAddon) {
            std::env::set_var(installer::RTXMFG_WITH_ENV, "1");
            // Two multi-frame-generation unlocks in one game fight each other.
            self.ada_mfg = false;
        } else {
            std::env::remove_var(installer::RTXMFG_WITH_ENV);
        }
        if self.ada_mfg {
            std::env::set_var(installer::ADA_MFG_ENV, "1");
        } else {
            std::env::remove_var(installer::ADA_MFG_ENV);
        }
        if self.opti_fg {
            std::env::set_var(installer::OPTI_FG_ENV, "1");
        } else {
            std::env::remove_var(installer::OPTI_FG_ENV);
        }
        std::env::set_var(
            installer::UPSTREAM_PRESET_ENV,
            if upstream {
                self.upstream_preset.to_string()
            } else {
                "0".to_owned()
            },
        );
        let sf_route = engine == Engine::ReShade
            && !upstream
            && installer::consumer() == installer::Consumer::ShortFuse
            && st
                .as_ref()
                .is_some_and(|g| g.mode == game::Mode::Native && !g.is32());
        let (tx, rx): (Sender<Msg>, Receiver<Msg>) = channel();
        self.rx = Some(rx);
        self.running = true;
        self.progress = 0;
        self.progress_msg.clear();
        self.log.clear();
        self.last_error = None;
        thread::spawn(move || {
            let out = if let Some(everything) = remove {
                let res = if everything {
                    installer::uninstall_all(&exe).map(|(mut r, kept)| {
                        r.extend(kept);
                        r
                    })
                } else {
                    installer::uninstall(&exe)
                };
                res.map(|r| {
                    format!(
                        "Removed: {}",
                        if r.is_empty() {
                            "nothing".into()
                        } else {
                            r.join(", ")
                        }
                    )
                })
                .map_err(|e| {
                    let dir = exe.parent().map(Path::to_path_buf).unwrap_or_default();
                    installer::access_denied_hint(&format!("{e:#}"), &dir)
                })
            } else {
                let p_tx = tx.clone();
                let s_tx = tx.clone();
                if switch_engine {
                    if let Err(e) = installer::uninstall_all(&exe) {
                        let _ = tx.send(Msg::Finished(Err(format!(
                            "Could not take the previous setup out: {e:#}"
                        ))));
                        return;
                    }
                }
                installer::run_all(
                    &exe,
                    engine,
                    with_renodx,
                    upstream,
                    &move |pct, msg| {
                        let _ = p_tx.send(Msg::Progress(pct, msg.to_owned()));
                    },
                    &move |i, n, name, state, detail| {
                        let line = match state {
                            StepState::Start => LogLine::Step(format!("[{}/{n}] {name}", i + 1)),
                            StepState::Done => LogLine::Ok(format!("ok: {detail}")),
                            StepState::Error => LogLine::Fail(format!("FAILED: {detail}")),
                        };
                        let _ = s_tx.send(Msg::Log(line));
                    },
                )
                .map(|_| {
                    if engine == Engine::Encore {
                        "Done. In game: Neural Rendering is on (it needs the game's DLSS Super Resolution); turn the game's own DLSS Frame Generation on for frame generation; Insert opens the RTX Encore menu.".to_owned()
                    } else if engine == Engine::MfgAddon {
                        "Done. In game: turn on the game's own DLSS Frame Generation; Home opens ReShade \u{2192} Add-ons tab \u{2192} the MFG unlock.".to_owned()
                    } else if engine == Engine::Mfg {
                        "Done. In game: turn on the game's own DLSS Frame Generation; Backspace opens the RTXMFG menu.".to_owned()
                    } else if engine == Engine::Opti {
                        "Done. In game: Insert opens the OptiScaler overlay → enable Neural Rendering.".to_owned()
                    } else if sf_route {
                        "Done. In game: Home opens ReShade → Add-ons tab → RenoDX DLSS → turn Neural Rendering on.".to_owned()
                    } else if engine == Engine::Aio {
                        "Done. In game: turn the game's own upscaling, anti-aliasing and frame generation off, run windowed; Home opens ReShade → Add-ons tab → Standalone DLSS-NR + SR.".to_owned()
                    } else {
                        "Done. In game: Home opens ReShade → Add-ons tab → DLSS 5 Neural Rendering → enable. (Home tab saying \"no effect files\" is normal on games with their own DLSS.)".to_owned()
                    }
                })
                .map_err(|e| {
                    if switch_engine {
                        format!(
                            "{e:#}\n\nThe previous setup was already taken out, so this game has none now. Press Install to set it up again from the top of its list, or open Show advanced options to choose one."
                        )
                    } else {
                        format!("{e:#}")
                    }
                })
            };
            let _ = tx.send(Msg::Finished(out));
        });
    }

    fn start_scan(&mut self, ctx: &egui::Context) {
        let (tx, rx) = channel::<Vec<Game>>();
        self.scan_rx = Some(rx);
        self.scanning = true;
        self.games.clear();
        self.posters.clear();
        self.meta.clear();
        let ctx = ctx.clone();
        thread::spawn(move || {
            let _ = tx.send(library::scan());
            ctx.request_repaint();
        });
    }

    /// Decode posters and inspect each game in the background, oldest last.
    fn start_game_details(&mut self, ctx: &egui::Context) {
        let games = self.games.clone();
        let (ptx, prx) = channel();
        let (mtx, mrx) = channel();
        self.poster_rx = Some(prx);
        self.meta_rx = Some(mrx);
        let ctx2 = ctx.clone();
        let g2 = games.clone();
        let cached = load_meta_cache();
        for (i, g) in games.iter().enumerate() {
            if let Some(m) = cached.get(&cache_key(&g.dir)) {
                self.meta.insert(i, m.clone());
            }
        }
        thread::spawn(move || {
            // One lookup for the whole scan; every game is then compared
            // against it by reading the markers this tool wrote.
            let latest = net::client()
                .map(|c| installer::Latest::fetch(&c))
                .unwrap_or_default();
            // Games this tool changed last time go first, so their state is
            // re-read before the long tail of untouched ones.
            let mut order: Vec<usize> = (0..g2.len()).collect();
            order.sort_by_key(|&i| {
                !cached
                    .get(&cache_key(&g2[i].dir))
                    .is_some_and(|m| m.installed)
            });
            let mut fresh = HashMap::new();
            for (n, i) in order.into_iter().enumerate() {
                let g = &g2[i];
                let meta = game::resolve_target(&g.dir)
                    .inspect(|(exe, _)| crate::pcgw::warm(exe))
                    .and_then(|(exe, _)| game::inspect(&exe))
                    .ok()
                    .map(|st| meta_from_status(&st, &latest));
                if let Some(m) = meta {
                    fresh.insert(cache_key(&g.dir), m.clone());
                    let _ = mtx.send((i, m));
                }
                if n % 8 == 7 {
                    ctx2.request_repaint();
                }
            }
            save_meta_cache(&fresh);
            ctx2.request_repaint();
        });
        let ctx3 = ctx.clone();
        thread::spawn(move || {
            let client = net::client().ok();
            for (i, g) in games.iter().enumerate() {
                let img = client
                    .as_ref()
                    .and_then(|c| library::poster_rgba(c, &g.poster))
                    .map(|rgba| {
                        // Cards are 150 px wide; 300x450 keeps 2x for HiDPI and saves VRAM.
                        let (w, h) = (rgba.width(), rgba.height());
                        let scale = (300.0 / w as f32).min(450.0 / h as f32).min(1.0);
                        let (nw, nh) = (
                            ((w as f32 * scale) as u32).max(1),
                            ((h as f32 * scale) as u32).max(1),
                        );
                        let small = image::imageops::resize(
                            &rgba,
                            nw,
                            nh,
                            image::imageops::FilterType::Triangle,
                        );
                        egui::ColorImage::from_rgba_unmultiplied(
                            [nw as usize, nh as usize],
                            small.as_raw(),
                        )
                    });
                let _ = ptx.send((i, img));
                if i % 4 == 3 {
                    ctx3.request_repaint();
                }
            }
            ctx3.request_repaint();
        });
    }

    fn pump_library(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.scan_rx {
            if let Ok(games) = rx.try_recv() {
                self.games = games;
                self.scanning = false;
                self.scan_rx = None;
                self.start_game_details(ctx);
            }
        }
        if let Some(rx) = &self.poster_rx {
            let mut got = Vec::new();
            while let Ok(m) = rx.try_recv() {
                got.push(m);
            }
            for (i, img) in got {
                let tex = img.map(|im| {
                    ctx.load_texture(format!("poster{i}"), im, egui::TextureOptions::LINEAR)
                });
                self.posters.insert(i, tex);
            }
        }
        if let Some(rx) = &self.meta_rx {
            while let Ok((i, m)) = rx.try_recv() {
                self.meta.insert(i, m);
            }
        }
    }

    /// Add a game by hand and keep it: it comes back on the next start (#28).
    fn add_game(&mut self, path: PathBuf, ctx: &egui::Context) {
        library::remember_added(&path);
        let mut added = library::added_games(std::slice::from_ref(&path));
        if let Some(g) = added.pop() {
            self.games.insert(0, g);
            library::sort_and_dedupe(&mut self.games);
            self.posters.clear();
            self.meta.clear();
            self.start_game_details(ctx);
        }
        self.open_game(path);
    }

    /// Install / Update from a Games card: resolve Shipping exe, keep progress on the card.
    /// Returns whether the install started; a game with problems does not, and
    /// is left for the user to open on its Setup page.
    fn update_game(&mut self, path: PathBuf, index: usize) -> bool {
        // Prefer the canonical Shipping exe from meta when we already inspected it.
        let target = self.meta.get(&index).map(|m| m.exe.clone()).unwrap_or(path);
        self.exe_text = target.to_string_lossy().into_owned();
        self.refresh();
        if let Some(Ok(st)) = &self.status {
            if !st.problems.is_empty() {
                self.page = Page::Setup;
                return false;
            }
            self.engine = if st.mfg_only {
                Engine::MfgAddon
            } else if st.rtxmfg {
                Engine::Mfg
            } else if st.opti {
                Engine::Opti
            } else if st.aio {
                Engine::Aio
            } else {
                Engine::ReShade
            };
            self.updating = Some(index);
            self.start(None);
            true
        } else {
            self.page = Page::Setup;
            false
        }
    }

    /// The folder (or exe) to install into for a library game: the folder, so
    /// the exe finder ranks every candidate (a store's launch exe can be a
    /// bootstrapper, #29), and the store's exe when nothing is found.
    fn launch_path(g: &library::Game) -> PathBuf {
        match game::resolve_target(&g.dir) {
            Ok(_) => g.dir.clone(),
            Err(_) => match &g.exe_hint {
                Some(e) if e.is_file() && game::exe_bitness(e).is_ok() => e.clone(),
                _ => g.dir.clone(),
            },
        }
    }

    /// Run the next game of "Update all" once nothing else is installing.
    fn step_update_queue(&mut self) {
        if self.running || self.update_queue.is_empty() {
            return;
        }
        let i = self.update_queue.remove(0);
        let Some(path) = self.games.get(i).map(Self::launch_path) else {
            return;
        };
        let page = self.page;
        // A game that cannot start (problems) must not pull the user off the
        // Games page in the middle of a batch.
        if !self.update_game(path, i) {
            self.page = page;
        }
    }

    /// Re-read one game after its install, so the card stops claiming an
    /// update is available the moment it is not.
    fn refresh_one(&mut self, index: usize, ctx: &egui::Context) {
        let Some(g) = self.games.get(index).cloned() else {
            return;
        };
        let (tx, rx) = channel();
        self.meta_one_rx = Some(rx);
        let ctx = ctx.clone();
        thread::spawn(move || {
            let latest = net::client()
                .map(|c| installer::Latest::fetch(&c))
                .unwrap_or_default();
            if let Some(m) = game::resolve_target(&g.dir)
                .inspect(|(exe, _)| crate::pcgw::warm(exe))
                .and_then(|(exe, _)| game::inspect(&exe))
                .ok()
                .map(|st| meta_from_status(&st, &latest))
            {
                let _ = tx.send((index, m));
            }
            ctx.request_repaint();
        });
    }

    fn open_game(&mut self, path: PathBuf) {
        self.exe_text = path.to_string_lossy().into_owned();
        self.refresh();
        self.page = Page::Setup;
        // Show this game's own last log, not the last game's.
        if !self.running {
            self.log = self
                .resolved_exe
                .as_ref()
                .and_then(|e| self.game_logs.get(e))
                .cloned()
                .unwrap_or_default();
        }
    }

    /// Re-check at most this often while the window is open.
    const UPDATE_CHECK_EVERY: std::time::Duration = std::time::Duration::from_secs(30 * 60);

    /// Called every frame: cheap, and only starts a request when the interval
    /// has passed and nothing else is in flight.
    fn maybe_recheck_update(&mut self) {
        if self.update_rx.is_some() || !matches!(self.update, UpdateState::Idle) {
            return;
        }
        if self.last_update_check.elapsed() >= Self::UPDATE_CHECK_EVERY {
            self.start_update_check();
        }
    }

    fn start_update_check(&mut self) {
        self.last_update_check = std::time::Instant::now();
        let (tx, rx) = channel::<UpdateState>();
        self.update_rx = Some(rx);
        thread::spawn(move || {
            let st = match update::check() {
                Ok(Some(av)) => UpdateState::Available(av),
                _ => UpdateState::Idle,
            };
            let _ = tx.send(st);
        });
    }

    fn start_update_download(&mut self, av: update::Available) {
        let (tx, rx) = channel::<UpdateState>();
        self.update_rx = Some(rx);
        self.update = UpdateState::Downloading(0, "Starting".into());
        thread::spawn(move || {
            let p_tx = tx.clone();
            let res = update::download_and_swap(&av, &move |pct, msg| {
                let _ = p_tx.send(UpdateState::Downloading(pct, msg.to_owned()));
            });
            match res {
                Ok(exe) => {
                    let _ = tx.send(UpdateState::Restarting);
                    if update::relaunch(&exe).is_ok() {
                        std::thread::sleep(std::time::Duration::from_millis(300));
                        std::process::exit(0);
                    }
                }
                Err(e) => {
                    let _ = tx.send(UpdateState::Failed(format!("{e:#}")));
                }
            }
        });
    }

    fn run_diagnose(&mut self) {
        let Some(exe) = self.exe() else { return };
        self.log.clear();
        self.progress_msg.clear();
        match diagnose::run(&exe) {
            Ok(findings) => {
                for f in findings {
                    let line = match f.level {
                        diagnose::Level::Ok => LogLine::Ok(format!("ok: {}", text::tidy(&f.text))),
                        diagnose::Level::Warn => {
                            LogLine::Plain(format!("warn: {}", text::tidy(&f.text)))
                        }
                        diagnose::Level::Bad => {
                            LogLine::Fail(format!("FAIL: {}", text::tidy(&f.text)))
                        }
                    };
                    self.log.push(line);
                }
            }
            Err(e) => self.log.push(LogLine::Fail(format!("{e:#}"))),
        }
    }

    fn save_report(&mut self) {
        let Some(exe) = self.exe() else { return };
        self.log.clear();
        self.progress_msg.clear();
        self.log.push(match crate::report::write_bundle(&exe) {
            Ok(p) => LogLine::Ok(format!(
                "Report written: {} — attach that zip to the GitHub issue.",
                p.display()
            )),
            Err(e) => LogLine::Fail(format!("{e:#}")),
        });
    }

    fn pump_update(&mut self) {
        let Some(rx) = &self.update_rx else { return };
        let mut last = None;
        while let Ok(m) = rx.try_recv() {
            last = Some(m);
        }
        if let Some(m) = last {
            let skip =
                matches!(&m, UpdateState::Available(av) if av.version == self.skipped_version);
            self.update = if skip { UpdateState::Idle } else { m };
        }
    }

    fn pump(&mut self) {
        let Some(rx) = &self.rx else { return };
        let mut finished = None;
        while let Ok(m) = rx.try_recv() {
            match m {
                Msg::Progress(p, s) => {
                    self.progress = p;
                    self.progress_msg = s;
                }
                Msg::Log(l) => self.log.push(l),
                Msg::Finished(r) => finished = Some(r),
            }
        }
        if let Some(r) = finished {
            self.rx = None;
            self.running = false;
            // The card to re-read: the one the install was started from, else
            // the one for the game on the Setup page (an install or Remove
            // started there used to leave its card showing the old setup until
            // a full rescan).
            let current = match &self.status {
                Some(Ok(st)) => card_for_exe(&st.exe, &self.games),
                _ => None,
            };
            if let Some(i) = self.updating.take().or(current) {
                self.pending_refresh = Some(i);
            }
            match r {
                Ok(msg) => {
                    self.progress = 100;
                    self.progress_msg = "Done.".into();
                    self.log.push(LogLine::Plain(msg));
                }
                Err(e) => {
                    self.progress_msg = "Failed.".into();
                    self.log.push(LogLine::Fail(e.clone()));
                    self.last_error = Some(e);
                }
            }
            self.refresh();
            // Keep this game's log; the next game of "Update all" clears the pane.
            if let Some(e) = self.resolved_exe.clone() {
                self.game_logs.insert(e, self.log.clone());
            }
        }
    }
}

/// The library card a game exe belongs to: the one whose folder holds it, and
/// the deepest such folder when one library folder sits inside another.
fn card_for_exe(exe: &Path, games: &[library::Game]) -> Option<usize> {
    let norm = |p: &Path| p.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
    let e = norm(exe);
    games
        .iter()
        .enumerate()
        .filter_map(|(i, g)| {
            let d = norm(&g.dir);
            let d = d.trim_end_matches('/');
            (e.len() > d.len() && e.starts_with(d) && e.as_bytes()[d.len()] == b'/')
                .then_some((d.len(), i))
        })
        .max()
        .map(|(_, i)| i)
}

struct Tile {
    title: &'static str,
    detail: &'static str,
    ok: fn(&GameStatus) -> bool,
    optional: bool,
}

const TILES_FEEDER: [Tile; 6] = [
    Tile {
        title: "ReShade",
        detail: "add-on build · dxgi.dll",
        ok: |s| s.reshade,
        optional: false,
    },
    Tile {
        title: "Shader headers",
        detail: "ReShade.fxh · ReShadeUI.fxh · DrawText.fxh",
        ok: |s| s.headers,
        optional: false,
    },
    Tile {
        title: "DLSS5-Feeder",
        detail: "dlss5-feed.addon64 · DLSS5_Feed.fx",
        ok: |s| s.feeder,
        optional: false,
    },
    Tile {
        title: "LumeniteFX",
        detail: "motion vectors · Kernel 2.0",
        ok: |s| s.lumenite,
        optional: false,
    },
    Tile {
        title: "DLSS 5 add-on · leaked",
        detail: "renodx-dlss5.addon64 · nvngx_dlssnr.dll",
        ok: |s| s.dlss5_addon && s.dlssnr,
        optional: false,
    },
    Tile {
        title: "nvngx_dlss.dll",
        detail: "DLSS runtime · the Feeder's NGX session needs it",
        ok: |s| s.dlss,
        optional: false,
    },
];

/// Same Feeder row as above, but the in-game half is addon32 on 32-bit titles.
const TILE_FEEDER_HELPER: Tile = Tile {
    title: "DLSS5-Feeder",
    detail: "dlss5-feed-helper.addon64 (64-bit helper mode) \u{00b7} DLSS5_Feed.fx",
    ok: |s| s.feeder,
    optional: false,
};
const TILE_FEEDER32: Tile = Tile {
    title: "DLSS5-Feeder",
    detail: "dlss5-feed.addon32 · DLSS5_Feed.fx (detail residual + Optical Flow)",
    ok: |s| s.feeder,
    optional: false,
};

const TILE_AIO: Tile = Tile {
    title: "Standalone AIO \u{00b7} experimental",
    detail: "standalone-dlssnr.addon64 + nvngx.dll (kibblerz) \u{00b7} nvngx_dlssnr.dll",
    ok: |s| s.aio && s.dlssnr,
    optional: false,
};

const TILE_MFG_ADDON: Tile = Tile {
    title: "RTX 40 MFG add-on",
    detail: "renodx-mfgunlock.addon64 (mavismmg) \u{00b7} ReShade \u{00b7} no DLSS 5",
    ok: |s| s.mfg,
    optional: false,
};

const TILE_RTXMFG: Tile = Tile {
    title: "Universal RTXMFG \u{00b7} experimental",
    detail: "RTXMFG.dll (dashdogy) under the game's proxy name \u{00b7} no ReShade, no DLSS 5",
    ok: |s| s.rtxmfg,
    optional: false,
};

const TILE_AIO_RUNTIME: Tile = Tile {
    title: "NVIDIA runtimes",
    detail: "nvngx_dlss.dll \u{00b7} nvngx_dlssg.dll for frame generation",
    ok: |s| s.dlss,
    optional: false,
};

const TILE_OPTI: Tile = Tile {
    title: "OptiScaler + NR pass",
    detail: "Dagherbou fork as dxgi.dll · Insert opens its overlay",
    ok: |s| s.opti,
    optional: false,
};

/// The OptiScaler route's neural consumer is built into OptiScaler itself, so
/// it needs the model and nothing else. Showing the ReShade route's add-on row
/// here left a finished install reporting "missing" (#66).
const TILE_OPTI_MODEL: Tile = Tile {
    title: "DLSS 5 model \u{00b7} leaked",
    detail: "nvngx_dlssnr.dll \u{00b7} OptiScaler's own NR pass consumes it",
    ok: |s| s.dlssnr,
    optional: false,
};

const TILES_NATIVE: [Tile; 4] = [
    Tile {
        title: "Game DLSS",
        detail: "nvngx_dlss.dll shipped by the game · add-on hooks it directly",
        ok: |_| true,
        optional: false,
    },
    Tile {
        title: "ReShade",
        detail: "add-on build · dxgi.dll",
        ok: |s| s.reshade,
        optional: false,
    },
    Tile {
        title: "DLSS 5 add-on · leaked",
        detail: "renodx-dlss5.addon64 · nvngx_dlssnr.dll",
        ok: |s| s.dlss5_addon && s.dlssnr,
        optional: false,
    },
    Tile {
        title: "DX11 bridge",
        detail: "dlss5-bridge.addon64 (NIGos) · D3D11 games",
        ok: |s| s.bridge,
        optional: true,
    },
];

const TILE_UPSTREAM: Tile = Tile {
    title: "Neural Upstream \u{00b7} experimental",
    detail: "nvngx.dll.addon64 (matiasLombo) \u{00b7} nvngx_dlssnr.dll",
    ok: |s| s.upstream && s.dlssnr,
    optional: false,
};

const TILE_SF: Tile = Tile {
    title: "ShortFuse's DLSS add-on",
    detail: "renodx-dlss.addon64 (ShortFuse) \u{00b7} nvngx_dlssnr.dll",
    ok: |s| s.sf && s.dlssnr,
    optional: false,
};

const TILE_HOST: Tile = Tile {
    title: "host64 helper (32-bit game or 64-bit DX10)",
    detail: "dlss5-feed-host64.exe + 64-bit ReShade · add-on and models live in host64\\",
    ok: |s| s.host_exe && s.host_reshade,
    optional: false,
};

const TILE_RENODX: Tile = Tile {
    title: "RenoDX HDR mod",
    detail: "game-specific renodx-*.addon64 · Home → Add-ons → RenoDX",
    ok: |s| s.renodx_mod.is_some(),
    optional: true,
};

const TILE_REFRAMEWORK: Tile = Tile {
    title: "REFramework",
    detail: "dinput8.dll · RE Engine games need it before ReShade",
    ok: |s| s.reframework,
    optional: false,
};

/// Shortens `text` until it measures within `max_w`, ending in an ellipsis.
///
/// egui will happily wrap a long title onto a second line that the caption has
/// no room for, and the clip rect then cuts that line through the middle of the
/// letters. One line that says it was shortened is honest; half a line is not.
fn truncate_to_fit(text: &str, max_w: f32, measure: impl Fn(&str) -> f32) -> String {
    if measure(text) <= max_w {
        return text.to_owned();
    }
    let mut end = text.len();
    while end > 0 {
        // Step back to a character boundary, never into the middle of one.
        end -= 1;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        let candidate = format!("{}\u{2026}", text[..end].trim_end());
        if measure(&candidate) <= max_w {
            return candidate;
        }
    }
    String::new()
}

fn tiles_for(
    st: Option<&GameStatus>,
    engine: Engine,
    renodx_on: bool,
    upstream_on: bool,
    sf_on: bool,
) -> Vec<&'static Tile> {
    let mut v = base_tiles(st, engine, upstream_on, sf_on);
    if st.is_some_and(|s| s.re_engine) {
        v.insert(0, &TILE_REFRAMEWORK);
    }
    if st.is_some_and(|s| s.uses_host()) {
        v.insert(1, &TILE_HOST);
    }
    if renodx_on || st.is_some_and(|s| s.renodx_mod.is_some()) {
        v.push(&TILE_RENODX);
    }
    v
}

fn base_tiles(
    st: Option<&GameStatus>,
    engine: Engine,
    upstream_on: bool,
    sf_on: bool,
) -> Vec<&'static Tile> {
    if engine == Engine::Mfg || st.is_some_and(|s| s.rtxmfg) {
        return vec![&TILE_RTXMFG];
    }
    if engine == Engine::MfgAddon || st.is_some_and(|s| s.mfg_only) {
        return vec![&TILE_MFG_ADDON];
    }
    if engine == Engine::Aio || st.is_some_and(|s| s.aio && !s.opti) {
        return vec![&TILES_NATIVE[1], &TILE_AIO, &TILE_AIO_RUNTIME];
    }
    match st.map(|s| s.mode) {
        Some(game::Mode::Native) if engine == Engine::Opti || st.is_some_and(|s| s.opti) => {
            vec![&TILES_NATIVE[0], &TILE_OPTI, &TILE_OPTI_MODEL]
        }
        Some(game::Mode::Native) => {
            let upstream = upstream_on || st.is_some_and(|s| s.upstream);
            let sf = !upstream && (sf_on || st.is_some_and(|s| s.sf && !s.dlss5_addon));
            let needs_bridge = st.is_some_and(|s| s.needs_bridge()) && !sf;
            TILES_NATIVE
                .iter()
                .filter(|t| t.title != "DX11 bridge" || needs_bridge)
                .map(|t| {
                    if upstream && t.title == "DLSS 5 add-on \u{00b7} leaked" {
                        &TILE_UPSTREAM
                    } else if sf && t.title == "DLSS 5 add-on \u{00b7} leaked" {
                        &TILE_SF
                    } else {
                        t
                    }
                })
                .collect()
        }
        _ => TILES_FEEDER
            .iter()
            .map(|t| {
                if t.title == "DLSS5-Feeder" && st.is_some_and(|s| s.helper) {
                    &TILE_FEEDER_HELPER
                } else if t.title == "DLSS5-Feeder" && st.is_some_and(|s| s.is32()) {
                    &TILE_FEEDER32
                } else {
                    t
                }
            })
            .collect(),
    }
}

/// The height an engine card needs at `col_w` for its text to stay inside
/// the border. A fixed 74 px fitted the two lines at 1500 px and let them
/// wrap past the bottom edge in narrower windows (#94).
fn engine_card_height(ui: &egui::Ui, col_w: f32, title: &str, lines: &[&str], note: &str) -> f32 {
    let painter = ui.painter();
    // Widest pill state, so the text column never grows when the state changes.
    let pill_w = painter
        .layout_no_wrap(
            "UNAVAILABLE".to_owned(),
            t::plex_semibold(10.0),
            t::TEXT_DIM,
        )
        .size()
        .x;
    let inner_w = (col_w - 38.0 - 12.0 - 32.0 - pill_w).max(40.0);
    let mut h = 10.0 + 8.0;
    h += painter
        .layout(title.to_owned(), t::plex_semibold(13.5), t::TEXT, inner_w)
        .size()
        .y;
    for l in lines
        .iter()
        .copied()
        .chain((!note.is_empty()).then_some(note))
    {
        h += 2.0
            + painter
                .layout(l.to_owned(), t::plex(11.0), t::TEXT, inner_w)
                .size()
                .y;
    }
    h.ceil().max(74.0)
}

/// One selectable engine card: painted like a component tile, but clickable,
/// with a radio dot, an accent border when chosen and a dimmed body when the
/// game cannot use it.
#[allow(clippy::too_many_arguments)]
fn engine_card(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    selected: bool,
    enabled: bool,
    title: &str,
    lines: &[&str],
    note: &str,
) -> bool {
    let resp = ui.allocate_rect(rect, egui::Sense::click());
    let hovered = enabled && resp.hovered();
    let fill = if selected {
        Color32::from_rgb(0x22, 0x27, 0x30)
    } else if hovered {
        Color32::from_rgb(0x1d, 0x21, 0x29)
    } else {
        t::TILE
    };
    let border = if selected {
        t::ACCENT
    } else if enabled {
        t::BORDER_STRONG
    } else {
        t::BORDER
    };
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(10), fill);
    painter.rect_stroke(
        rect,
        CornerRadius::same(10),
        Stroke::new(if selected { 2.0 } else { 1.0 }, border),
        StrokeKind::Inside,
    );

    // radio dot
    let c = egui::pos2(rect.left() + 20.0, rect.top() + 22.0);
    if selected {
        painter.circle_filled(c, 8.0, t::ACCENT);
        painter.circle_filled(c, 3.4, t::BG);
    } else {
        painter.circle_stroke(
            c,
            7.5,
            Stroke::new(1.6, if enabled { t::TEXT_DIM } else { t::RING_OFF }),
        );
    }

    // Right-hand pill: what clicking does. Makes the card read as a choice,
    // unlike the flat component list below it.
    let pill_text = if selected {
        "SELECTED"
    } else if enabled {
        "CHOOSE"
    } else {
        "UNAVAILABLE"
    };
    let pill_font = t::plex_semibold(10.0);
    // The colour is baked into the galley at layout time; the one passed to
    // painter.galley() is only a fallback. Laying out in BG and "recolouring"
    // later drew CHOOSE in the background colour on every build so far (#77).
    let pill_color = if selected {
        t::BG
    } else if enabled {
        t::TEXT_SOFT
    } else {
        t::TEXT_DIM
    };
    let galley = painter.layout_no_wrap(pill_text.to_owned(), pill_font, pill_color);
    let pill = egui::Rect::from_min_size(
        egui::pos2(rect.right() - galley.size().x - 32.0, rect.top() + 12.0),
        galley.size() + Vec2::new(20.0, 8.0),
    );
    if selected {
        painter.rect_filled(pill, CornerRadius::same(12), t::ACCENT);
        painter.galley(pill.min + Vec2::new(10.0, 4.0), galley, t::BG);
    } else {
        painter.rect_stroke(
            pill,
            CornerRadius::same(12),
            Stroke::new(
                1.0,
                if enabled {
                    t::TEXT_MUTED
                } else {
                    t::BORDER_STRONG
                },
            ),
            StrokeKind::Inside,
        );
        painter.galley(
            pill.min + Vec2::new(10.0, 4.0),
            galley,
            // TEXT_OFF on the tile fill was barely legible (#77).
            if enabled { t::TEXT_SOFT } else { t::TEXT_DIM },
        );
    }

    let title_color = if !enabled {
        t::TEXT_DIM
    } else if selected {
        t::TEXT
    } else {
        t::TEXT_SOFT
    };
    let inner = egui::Rect::from_min_max(
        egui::pos2(rect.left() + 38.0, rect.top() + 10.0),
        egui::pos2(pill.left() - 12.0, rect.bottom() - 8.0),
    );
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::top_down(Align::Min)),
        |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.label(
                RichText::new(title)
                    .font(t::plex_semibold(13.5))
                    .color(title_color),
            );
            for l in lines {
                ui.label(RichText::new(*l).font(t::plex(11.0)).color(if enabled {
                    t::TEXT_MUTED
                } else {
                    t::TEXT_DIM
                }));
            }
            if !note.is_empty() {
                ui.label(RichText::new(note).font(t::plex(11.0)).color(t::TEXT_DIM));
            }
        },
    );
    enabled && resp.clicked()
}

fn chip(ui: &mut egui::Ui, text: &str, color: Color32, outlined: bool) {
    Frame::new()
        .stroke(Stroke::new(1.0, if outlined { color } else { t::BORDER }))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(Margin::symmetric(7, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).font(t::mono(10.0)).color(color));
        });
}

fn tile(ui: &mut egui::Ui, rect: egui::Rect, tl: &Tile, st: Option<&GameStatus>) {
    // A status row, not a control: no border, no fill, a check / ring / dash
    // glyph and two lines of text. The hover shows nothing clickable.
    let ok = st.map(tl.ok).unwrap_or(false);
    let dashed = tl.optional && !ok;
    let inner = rect.shrink2(Vec2::new(6.0, 4.0));
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::left_to_right(Align::Center)),
        |ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            paint_status_glyph(ui, ok, tl.optional);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                let title_color = if ok {
                    t::TEXT
                } else if dashed {
                    t::TEXT_DIM
                } else {
                    t::TEXT_OFF
                };
                ui.label(
                    RichText::new(tl.title)
                        .font(t::plex_medium(12.5))
                        .color(title_color),
                );
                ui.label(
                    RichText::new(tl.detail)
                        .font(t::plex(10.5))
                        .color(if dashed { t::TEXT_DIM } else { t::TEXT_MUTED }),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let (text, color) = if ok {
                    ("installed", t::ACCENT)
                } else if dashed {
                    ("not needed", t::TEXT_DIM)
                } else {
                    ("missing", t::TEXT_MUTED)
                };
                ui.label(RichText::new(text).font(t::plex(10.5)).color(color));
            });
        },
    );
    // Hairline under each row, so the list reads as a table.
    ui.painter().hline(
        rect.left() + 6.0..=rect.right() - 6.0,
        rect.bottom(),
        Stroke::new(1.0, t::BORDER),
    );
}

/// Filled check (installed), hollow ring (missing), dash (optional, not needed).
fn paint_status_glyph(ui: &mut egui::Ui, ok: bool, optional: bool) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(16.0), egui::Sense::hover());
    let p = ui.painter();
    let c = rect.center();
    if ok {
        p.circle_filled(c, 7.0, t::ACCENT);
        let s = Stroke::new(1.7, t::BG);
        p.line_segment([c + Vec2::new(-3.2, 0.2), c + Vec2::new(-1.1, 2.3)], s);
        p.line_segment([c + Vec2::new(-1.1, 2.3), c + Vec2::new(3.2, -2.1)], s);
    } else if optional {
        p.line_segment(
            [c + Vec2::new(-4.0, 0.0), c + Vec2::new(4.0, 0.0)],
            Stroke::new(1.6, t::RING_OFF),
        );
    } else {
        p.circle_stroke(c, 6.2, Stroke::new(1.4, t::TEXT_DIM));
    }
}

const CARD_W: f32 = 150.0;
const CARD_GAP: f32 = 14.0;
const CAPTION_H: f32 = 40.0;

impl App {
    fn games_page(&mut self, ui: &mut egui::Ui) {
        if self.store_icons.is_empty() {
            self.store_icons = load_store_icons(ui.ctx());
        }
        // ── header ────────────────────────────────────────────────
        let dx12 = self
            .meta
            .values()
            .filter(|m| m.api.starts_with("DirectX 12"))
            .count();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            ui.label(RichText::new("Games").font(t::sora(16.0)).color(t::TEXT));
            let summary = if self.scanning {
                "scanning Steam, Epic, GOG and Xbox…".to_owned()
            } else {
                format!("{} found · {dx12} on DirectX 12", self.games.len())
            };
            ui.label(
                RichText::new(summary)
                    .font(t::plex(12.0))
                    .color(t::TEXT_MUTED),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let btn = |text: &str, accent: bool| {
                    egui::Button::new(
                        RichText::new(text)
                            .font(t::plex_medium(12.5))
                            .color(if accent { t::BG } else { t::TEXT_OFF }),
                    )
                    .fill(if accent {
                        t::ACCENT
                    } else {
                        Color32::TRANSPARENT
                    })
                    .stroke(Stroke::new(
                        1.0,
                        if accent { t::ACCENT } else { t::BORDER_STRONG },
                    ))
                    .corner_radius(CornerRadius::same(8))
                    .min_size(Vec2::new(96.0, 34.0))
                };
                if ui
                    // Rescanning mid-install would renumber the cards under the
                    // one being worked on.
                    .add_enabled(!self.scanning && !self.running, btn("Rescan", true))
                    .clicked()
                {
                    self.start_scan(ui.ctx());
                }
                if ui.add(btn("Add a folder", false)).clicked() {
                    if let Some(p) = rfd::FileDialog::new()
                        .set_title("Pick the game's install folder")
                        .pick_folder()
                    {
                        self.add_game(p, ui.ctx());
                    }
                }
                if ui.add(btn("Add a game", false)).clicked() {
                    if let Some(p) = rfd::FileDialog::new()
                        .add_filter("Executables", &["exe", "bin"])
                        .pick_file()
                    {
                        self.add_game(p, ui.ctx());
                    }
                }
                let sort_label = if self.settings.sort_newest {
                    "Sort: Newest"
                } else {
                    "Sort: A-Z"
                };
                if ui
                    .add(btn(sort_label, false))
                    .on_hover_text("Switch between alphabetical and newest install first")
                    .clicked()
                {
                    self.settings.sort_newest = !self.settings.sort_newest;
                    let _ = self.settings.save();
                }
                let search = egui::TextEdit::singleline(&mut self.search)
                    .font(t::plex(12.0))
                    .hint_text(RichText::new("Search").color(t::TEXT_DIM))
                    .desired_width(160.0);
                ui.add(search);
            });
        });
        ui.add_space(4.0);

        // ── grid, grouped by store ────────────────────────────────
        let needle = self.search.trim().to_ascii_lowercase();
        let mut clicked: Option<(PathBuf, usize)> = None;
        let mut forgotten: Option<PathBuf> = None;
        let mut update = false;
        let mut update_all = false;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 10.0;
                // Room for the scrollbar, then as many columns as fit at the
                // minimum width; the cards then grow to fill the row (up to 190 px).
                let avail = ui.available_width() - 14.0;
                let cols = ((avail + CARD_GAP) / (CARD_W + CARD_GAP)).floor().max(1.0) as usize;
                let card_w =
                    ((avail - CARD_GAP * (cols as f32 - 1.0)) / cols as f32).clamp(CARD_W, 190.0);
                let poster_h = (card_w * 1.5).round();
                // None = "Installed by this tool", always first: the whole
                // point is to see at a glance what has been modified and
                // what has fallen behind.
                let sections: [Option<Store>; 8] = [
                    None,
                    Some(Store::Manual),
                    Some(Store::Steam),
                    Some(Store::Epic),
                    Some(Store::Gog),
                    Some(Store::Xbox),
                    Some(Store::Ea),
                    Some(Store::Ubisoft),
                ];
                for section in sections {
                    let mut idx: Vec<usize> = self
                        .games
                        .iter()
                        .enumerate()
                        .filter(|(i, g)| {
                            let ours = self.meta.get(i).is_some_and(|m| m.installed);
                            let in_section = match section {
                                None => ours,
                                Some(st) => g.store == st && !ours,
                            };
                            in_section
                                && (needle.is_empty()
                                    || g.title.to_ascii_lowercase().contains(&needle))
                        })
                        .map(|(i, _)| i)
                        .collect();
                    if idx.is_empty() {
                        continue;
                    }
                    if self.settings.sort_newest {
                        idx.sort_by_cached_key(|&i| {
                            (
                                std::cmp::Reverse(self.games[i].installed),
                                self.games[i].title.to_lowercase(),
                            )
                        });
                    } else {
                        idx.sort_by_cached_key(|&i| self.games[i].title.to_lowercase());
                    }
                    let ready = idx
                        .iter()
                        .filter(|i| self.meta.get(i).is_some_and(|m| m.ready))
                        .count();
                    let stale_idx: Vec<usize> = idx
                        .iter()
                        .copied()
                        .filter(|i| self.meta.get(i).is_some_and(|m| !m.stale.is_empty()))
                        .collect();
                    let stale = stale_idx.len();
                    let batch_busy = self.running || !self.update_queue.is_empty();
                    let queued = self.update_queue.len();
                    ui.horizontal(|ui| {
                        ui.set_max_width(avail);
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.label(
                            RichText::new(match section {
                                None => "Installed by this tool",
                                Some(st) => st.label(),
                            })
                            .font(t::plex_semibold(13.0))
                            .color(t::TEXT),
                        );
                        ui.label(
                            RichText::new(idx.len().to_string())
                                .font(t::plex(12.0))
                                .color(t::TEXT_DIM),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if stale > 0 {
                                let label = if queued > 0 {
                                    format!("Updating\u{2026} {queued} more")
                                } else {
                                    format!("Update all ({stale})")
                                };
                                if ui
                                    .add_enabled(!batch_busy, egui::Button::new(label))
                                    .on_hover_text("Update every game listed here that is out of date, one after another")
                                    .clicked()
                                {
                                    update_all = true;
                                }
                                ui.label(
                                    RichText::new(format!("{stale} need updating"))
                                        .font(t::plex(11.5))
                                        .color(t::WARN),
                                );
                            } else if ready > 0 {
                                ui.label(
                                    RichText::new(format!("{ready} ready for DLSS 5"))
                                        .font(t::plex(11.5))
                                        .color(t::ACCENT),
                                );
                            }
                        });
                    });
                    for row in idx.chunks(cols) {
                        let (row_rect, _) = ui.allocate_exact_size(
                            Vec2::new(avail, poster_h + CAPTION_H),
                            egui::Sense::hover(),
                        );
                        for (k, &i) in row.iter().enumerate() {
                            let x = row_rect.left() + k as f32 * (card_w + CARD_GAP);
                            let rect = egui::Rect::from_min_size(
                                egui::pos2(x, row_rect.top()),
                                Vec2::new(card_w, poster_h + CAPTION_H),
                            );
                            let action = self.game_card(ui, rect, i);
                            if action == CardAction::Forget {
                                forgotten = Some(self.games[i].dir.clone());
                            }
                            if matches!(action, CardAction::Open | CardAction::Update) {
                                update = action == CardAction::Update;
                                let path = Self::launch_path(&self.games[i]);
                                clicked = Some((path, i));
                            }
                        }
                    }
                    ui.add_space(10.0);
                }
                if !self.scanning && self.games.is_empty() {
                    ui.add_space(40.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new(
                                "No installed games found from Steam, Epic, GOG or Xbox.",
                            )
                            .font(t::plex(13.0))
                            .color(t::TEXT_MUTED),
                        );
                        ui.label(
                            RichText::new("Use Add a folder to point at a game by hand.")
                                .font(t::plex(12.0))
                                .color(t::TEXT_DIM),
                        );
                    });
                }
            });
        if let Some(p) = forgotten {
            library::forget_added(&p);
            self.games
                .retain(|g| !(g.store == Store::Manual && g.dir == p));
        }
        if let Some((p, index)) = clicked {
            if update {
                self.update_game(p, index);
            } else {
                self.open_game(p);
            }
        }
        if update_all {
            // Every game on the page that shows an update, in the order shown.
            self.update_queue = (0..self.games.len())
                .filter(|i| {
                    self.meta
                        .get(i)
                        .is_some_and(|m| m.installed && !m.stale.is_empty())
                })
                .collect();
        }
    }

    /// One poster card, and what it was asked to do.
    fn game_card(&self, ui: &mut egui::Ui, rect: egui::Rect, i: usize) -> CardAction {
        let g = &self.games[i];
        let resp = ui.interact(rect, ui.id().with(("card", i)), egui::Sense::click());
        let hovered = resp.hovered();
        let p = ui.painter();
        let r = CornerRadius::same(10);
        p.rect_filled(rect, r, t::TILE);
        let poster =
            egui::Rect::from_min_size(rect.min, Vec2::new(rect.width(), rect.height() - CAPTION_H));
        match self.posters.get(&i) {
            Some(Some(tex)) => {
                let top = CornerRadius {
                    nw: 10,
                    ne: 10,
                    sw: 0,
                    se: 0,
                };
                let [tw, th] = tex.size();
                let aspect = tw as f32 / th.max(1) as f32;
                if (aspect - 2.0 / 3.0).abs() < 0.08 {
                    // Real 600x900 art: fill the frame.
                    egui::Image::from_texture(tex)
                        .fit_to_exact_size(poster.size())
                        .corner_radius(top)
                        .paint_at(ui, poster);
                } else {
                    // Landscape header, logo or icon: contain it on the dark card.
                    p.rect_filled(poster, top, t::BG);
                    let scale = (poster.width() / tw as f32).min(poster.height() / th as f32);
                    let size = Vec2::new(tw as f32 * scale, th as f32 * scale);
                    let inner = egui::Rect::from_center_size(poster.center(), size);
                    egui::Image::from_texture(tex)
                        .fit_to_exact_size(size)
                        .paint_at(ui, inner);
                }
            }
            Some(None) | None => {
                // No artwork (yet): title on the dark card.
                p.rect_filled(
                    poster,
                    CornerRadius {
                        nw: 10,
                        ne: 10,
                        sw: 0,
                        se: 0,
                    },
                    t::BG,
                );
                p.text(
                    poster.center(),
                    egui::Align2::CENTER_CENTER,
                    if self.posters.contains_key(&i) {
                        &g.title
                    } else {
                        "…"
                    },
                    t::sora(13.0),
                    t::TEXT_MUTED,
                );
            }
        }
        let p = ui.painter();
        // DirectX chip, top right.
        if let Some(m) = self.meta.get(&i) {
            let font = t::plex_semibold(9.5);
            let galley = p.layout_no_wrap(m.api.to_owned(), font.clone(), t::BG);
            let pad = Vec2::new(7.0, 3.0);
            let chip = egui::Rect::from_min_size(
                egui::pos2(
                    poster.right() - galley.size().x - pad.x * 2.0 - 8.0,
                    poster.top() + 8.0,
                ),
                galley.size() + pad * 2.0,
            );
            p.rect_filled(chip, CornerRadius::same(6), t::ACCENT);
            p.galley(chip.min + pad, galley, t::BG);
            // A game this tool set up whose files upstream has moved past.
            if !m.stale.is_empty() && self.updating != Some(i) {
                let galley = p.layout_no_wrap("UPDATE".to_owned(), font, t::BG);
                let badge = egui::Rect::from_min_size(
                    egui::pos2(poster.left() + 8.0, poster.top() + 8.0),
                    galley.size() + pad * 2.0,
                );
                p.rect_filled(badge, CornerRadius::same(6), t::WARN);
                p.galley(badge.min + pad, galley, t::BG);
            }
            // Status line over the bottom of the poster.
            let band = egui::Rect::from_min_max(
                egui::pos2(poster.left(), poster.bottom() - 26.0),
                poster.max,
            );
            p.rect_filled(band, CornerRadius::ZERO, Color32::from_black_alpha(170));
            let mut x = band.left() + 10.0;
            let dlss_label = if m.has_dlss { "DLSS own" } else { "no DLSS" };
            // A game nothing has been done to has no third state to report, and
            // an em dash on its own read as a rendering fault rather than as
            // "not installed" (#77).
            let ready_label = if !m.stale.is_empty() {
                Some("stale")
            } else if m.ready {
                Some("ready")
            } else if m.installed {
                Some("partial")
            } else {
                None
            };
            for (on, label) in [
                (m.has_dlss, Some(dlss_label)),
                (m.addon || m.installed, Some(m.engine_path.as_str())),
                (m.ready && m.stale.is_empty(), ready_label),
            ] {
                let Some(label) = label else { continue };
                let cy = band.center().y;
                // Three labels do not always fit the poster's width, and the
                // last one ran out past the card's border rather than being
                // dropped (#77). The dots are a summary; a summary that
                // overflows is worse than a shorter one.
                let w = p
                    .layout_no_wrap(label.to_owned(), t::plex_medium(10.5), t::TEXT_SOFT)
                    .size()
                    .x;
                if x + 11.0 + w > band.right() - 6.0 {
                    break;
                }
                p.circle_filled(
                    egui::pos2(x + 3.0, cy),
                    3.0,
                    if on { t::ACCENT } else { t::TEXT_DIM },
                );
                let galley = p.layout_no_wrap(label.to_owned(), t::plex_medium(10.5), t::TEXT_SOFT);
                p.galley(
                    egui::pos2(x + 11.0, cy - galley.size().y / 2.0),
                    galley.clone(),
                    t::TEXT_SOFT,
                );
                x += 11.0 + galley.size().x + 10.0;
            }
            // Warning mark under the DirectX chip: the Install / Re-install button
            // sits over the bottom of the poster, and the mark used to be under it.
            if m.shaders_missing || m.wrong_folder.is_some() {
                let warn = p.layout_no_wrap("!".to_owned(), t::plex_semibold(10.0), t::BG);
                let badge = egui::Rect::from_min_size(
                    egui::pos2(poster.right() - 22.0, poster.top() + 34.0),
                    warn.size() + Vec2::new(10.0, 4.0),
                );
                p.rect_filled(badge, CornerRadius::same(6), t::WARN);
                p.galley(badge.min + Vec2::new(5.0, 2.0), warn, t::BG);
            }
        }
        // Caption: store mark on the left, title beside it.
        let cap = egui::Rect::from_min_max(egui::pos2(rect.left(), poster.bottom()), rect.max);
        let mark = egui::Rect::from_min_size(
            egui::pos2(cap.left() + 10.0, cap.top() + 9.0),
            Vec2::splat(16.0),
        );
        store_mark(ui, &self.store_icons, mark, g.store, t::TEXT_OFF);
        let title_x = mark.right() + 7.0;
        // The title used to wrap to two lines and then have the second line
        // sliced in half by the caption's clip rect, which reads as the text
        // being cut off mid-word — because it is (#77). One line, ellipsis.
        let avail = cap.right() - title_x - 8.0;
        let measure = |t: &str| {
            p.layout_no_wrap(t.to_owned(), t::plex_medium(12.0), t::TEXT)
                .size()
                .x
        };
        let title = p.layout_no_wrap(
            truncate_to_fit(&g.title, avail, measure),
            t::plex_medium(12.0),
            t::TEXT,
        );
        let clip = egui::Rect::from_min_max(cap.min, egui::pos2(cap.right(), cap.bottom() - 4.0));
        ui.painter().with_clip_rect(clip).galley(
            egui::pos2(title_x, cap.top() + 8.0),
            title,
            t::TEXT,
        );
        p.rect_stroke(
            rect,
            r,
            Stroke::new(1.0, if hovered { t::ACCENT } else { t::BORDER }),
            StrokeKind::Inside,
        );
        if hovered {
            let m = self.meta.get(&i);
            let stale = m
                .filter(|m| !m.stale.is_empty())
                .map(|m| format!("\n\nOut of date:\n  {}", m.stale.join("\n  ")))
                .unwrap_or_default();
            let mut caps = String::new();
            if let Some(m) = m {
                let mut bits = Vec::new();
                if m.rt_likely {
                    bits.push("RT-likely");
                }
                if m.unreal_likely {
                    bits.push("Unreal");
                }
                if m.unity_likely {
                    bits.push("Unity");
                }
                if m.re_engine {
                    bits.push("RE Engine");
                }
                if !bits.is_empty() {
                    caps = format!("\nCaps: {}", bits.join(", "));
                }
                if m.shaders_missing {
                    caps.push_str("\nWarning: shaders missing");
                }
                if let Some(w) = &m.wrong_folder {
                    caps.push_str(&format!("\nWarning: {w}"));
                }
            }
            resp.clone().on_hover_text(format!(
                "{}{}\n{}{stale}{caps}",
                g.title,
                caps,
                g.dir.display()
            ));
        }
        // Being installed right now: dim the poster, say so, and show how far
        // along it is, right where the user asked for it.
        if self.updating == Some(i) {
            let p = ui.painter();
            p.rect_filled(poster, r, Color32::from_black_alpha(190));
            let pct = self.progress.min(100);
            let title = p.layout_no_wrap(
                if self.running {
                    format!("Updating… {pct}%")
                } else {
                    "Finishing…".to_owned()
                },
                t::plex_semibold(13.0),
                t::TEXT,
            );
            p.galley(
                egui::pos2(
                    poster.center().x - title.size().x / 2.0,
                    poster.center().y - 22.0,
                ),
                title,
                t::TEXT,
            );
            // Which step, so a long download does not look stuck.
            if !self.progress_msg.is_empty() {
                let step = p.layout(
                    self.progress_msg.clone(),
                    t::plex(10.5),
                    t::TEXT_SOFT,
                    poster.width() - 20.0,
                );
                p.galley(
                    egui::pos2(poster.center().x - step.size().x / 2.0, poster.center().y),
                    step,
                    t::TEXT_SOFT,
                );
            }
            let track = egui::Rect::from_min_size(
                egui::pos2(poster.left() + 16.0, poster.bottom() - 26.0),
                Vec2::new(poster.width() - 32.0, 4.0),
            );
            p.rect_filled(track, CornerRadius::same(2), t::BORDER_STRONG);
            let done = egui::Rect::from_min_size(
                track.min,
                Vec2::new(track.width() * pct as f32 / 100.0, track.height()),
            );
            p.rect_filled(done, CornerRadius::same(2), t::ACCENT);
        }
        let mut action = if resp.clicked() && self.updating != Some(i) {
            CardAction::Open
        } else {
            CardAction::None
        };
        let installed = self.meta.get(&i).is_some_and(|m| m.installed);
        let stale = self.meta.get(&i).is_some_and(|m| !m.stale.is_empty());
        let meta_ready = self.meta.contains_key(&i);
        // Primary Install / Update on the card (not only the context menu).
        if meta_ready && self.updating != Some(i) && !self.running {
            let label = if !installed {
                "Install"
            } else if stale {
                "Update"
            } else {
                "Re-install"
            };
            let btn_h = 28.0;
            let btn = egui::Rect::from_min_size(
                egui::pos2(poster.left() + 10.0, poster.bottom() - btn_h - 30.0),
                Vec2::new(poster.width() - 20.0, btn_h),
            );
            let btn_resp =
                ui.interact(btn, ui.id().with(("card_install", i)), egui::Sense::click());
            let fill = if btn_resp.hovered() {
                t::ACCENT
            } else {
                Color32::from_black_alpha(200)
            };
            ui.painter().rect_filled(btn, CornerRadius::same(7), fill);
            ui.painter().rect_stroke(
                btn,
                CornerRadius::same(7),
                Stroke::new(1.0, t::BORDER_STRONG),
                StrokeKind::Inside,
            );
            let galley = ui.painter().layout_no_wrap(
                label.to_owned(),
                t::plex_semibold(12.0),
                if btn_resp.hovered() { t::BG } else { t::TEXT },
            );
            ui.painter().galley(
                egui::pos2(
                    btn.center().x - galley.size().x / 2.0,
                    btn.center().y - galley.size().y / 2.0,
                ),
                galley,
                t::TEXT,
            );
            if btn_resp.clicked() {
                action = CardAction::Update;
            }
        }
        if installed || g.store == Store::Manual {
            resp.context_menu(|ui| {
                if installed {
                    let label = if stale { "Update" } else { "Re-install" };
                    if ui
                        .add_enabled(!self.running, egui::Button::new(label))
                        .clicked()
                    {
                        action = CardAction::Update;
                        ui.close();
                    }
                }
                if g.store == Store::Manual && ui.button("Forget this game").clicked() {
                    action = CardAction::Forget;
                    ui.close();
                }
            });
        }
        action
    }

    fn settings_page(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Settings").font(t::sora(16.0)).color(t::TEXT));
        ui.label(
            RichText::new(
                "User install defaults — saved to settings.json and applied on new Install \
                 (optional: Apply to the game open on Setup). Separate from Feeder built-in \
                 defaults (what the add-on writes when no dlss5-feed.cfg exists).",
            )
            .font(t::plex(12.0))
            .color(t::TEXT_MUTED),
        );
        ui.add_space(10.0);

        ui.label(
            RichText::new("Quality seed (user install)")
                .font(t::plex_semibold(13.0))
                .color(t::TEXT),
        );
        ui.horizontal(|ui| {
            for c in [
                QualityChoice::Auto,
                QualityChoice::Low,
                QualityChoice::Medium,
                QualityChoice::High,
            ] {
                let on = self.settings.quality_choice() == c;
                if ui.selectable_label(on, c.label()).clicked() {
                    self.settings.set_quality_choice(c);
                }
            }
        });

        ui.add_space(8.0);
        ui.label(
            RichText::new("Feeder knobs (user install overrides)")
                .font(t::plex_semibold(13.0))
                .color(t::TEXT),
        );
        ui.label(
            RichText::new(
                "Unset sliders follow the quality seed. Explicit values override on Install.",
            )
            .font(t::plex(11.0))
            .color(t::TEXT_DIM),
        );
        {
            let k = &mut self.settings.knobs;
            let mut work = k.work_resolution.unwrap_or(100);
            if ui
                .add(egui::Slider::new(&mut work, 50..=100).text("work_resolution %"))
                .changed()
            {
                k.work_resolution = Some(work);
            }
            let mut ofa = k.ofa_enabled.unwrap_or(false);
            if ui.checkbox(&mut ofa, "ofa_enabled").changed() {
                k.ofa_enabled = Some(ofa);
            }
            let mut reset = k.reset_mode.unwrap_or(2);
            if ui
                .add(
                    egui::Slider::new(&mut reset, 0..=2)
                        .text("reset_mode (0 off / 1 every / 2 adaptive)"),
                )
                .changed()
            {
                k.reset_mode = Some(reset);
            }
            let mut ls = k.light_stab.unwrap_or(false);
            if ui.checkbox(&mut ls, "light_stab").changed() {
                k.light_stab = Some(ls);
            }
            let mut ev = k.engine_velocity.unwrap_or(true);
            if ui.checkbox(&mut ev, "engine_velocity").changed() {
                k.engine_velocity = Some(ev);
            }
        }

        ui.add_space(8.0);
        ui.label(
            RichText::new("Overlay UX (user install)")
                .font(t::plex_semibold(13.0))
                .color(t::TEXT),
        );
        ui.add(egui::Slider::new(&mut self.settings.overlay.log_detail, 0..=2).text("log_detail"));
        ui.add(
            egui::Slider::new(&mut self.settings.overlay.evaluate_stride, 1..=4)
                .text("evaluate_stride"),
        );
        ui.add(egui::Slider::new(&mut self.settings.overlay.log_frames, 0..=20).text("log_frames"));

        ui.add_space(12.0);
        ui.horizontal(|ui| {
            if ui.button("Save settings.json").clicked() {
                if let Err(e) = self.settings.save() {
                    self.last_error = Some(format!("{e:#}"));
                }
            }
            if ui
                .add_enabled(
                    self.resolved_exe.is_some(),
                    egui::Button::new("Apply defaults to this game"),
                )
                .clicked()
            {
                let _ = self.settings.save();
                self.apply_settings_to_game();
            }
            if ui
                .button("Reset to Feeder defaults")
                .on_hover_text(
                    "Restore form to Feeder stock: work_resolution=100, ofa off (grid 2 / perf 10), \
                     reset_mode=2 adaptive, light_stab off, engine_velocity on, overlay log_detail=1 / \
                     evaluate_stride=1 / log_frames=3, quality Auto.",
                )
                .clicked()
            {
                self.settings.reset_to_feeder_defaults();
            }
        });
        ui.label(
            RichText::new(
                "Feeder built-in defaults = stock add-on cfg (not your settings.json). \
                 Reset above copies those into this form; Save to persist.",
            )
            .font(t::plex(11.0))
            .color(t::TEXT_DIM),
        );
        ui.label(
            RichText::new(format!("File: {}", Settings::path().display()))
                .font(t::mono(11.0))
                .color(t::TEXT_DIM),
        );
    }

    fn knobs_panel(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.separator();
        ui.label(
            RichText::new("Feeder knobs (offline)")
                .font(t::plex_semibold(13.0))
                .color(t::TEXT),
        );
        if self.knobs.is_none() {
            if self.knobs_err.is_some() {
                // The Install button above is the one to press; a second one
                // here read as two different installs (#77).
                ui.label(
                    RichText::new("These appear once DLSS5-Feeder is installed in this game.")
                        .font(t::plex(12.0))
                        .color(t::TEXT_MUTED),
                );
            } else {
                ui.label(
                    RichText::new("Select a game first.")
                        .font(t::plex(12.0))
                        .color(t::TEXT_DIM),
                );
            }
            return;
        }

        let mut changed = false;
        {
            let k = self.knobs.as_mut().unwrap();
            let wr = ui
                .add(egui::Slider::new(&mut k.work_resolution, 50..=100).text("work_resolution %"))
                .changed();
            changed |= wr;
            let sharp = ui
                .add(egui::Slider::new(&mut k.work_sharpness, 0.0..=1.0).text("work_sharpness"))
                .changed();
            changed |= sharp;
            changed |= ui
                .checkbox(&mut k.ofa_enabled, "Optical Flow (ofa)")
                .changed();
            if k.ofa_enabled {
                changed |= ui
                    .add(egui::Slider::new(&mut k.ofa_grid, 0..=4).text("ofa_grid"))
                    .changed();
            }
            let reset = ui
                .add(egui::Slider::new(&mut k.reset_mode, 0..=2).text("reset_mode"))
                .changed();
            changed |= reset;
            changed |= ui.checkbox(&mut k.light_stab, "light_stab").changed();
            changed |= ui
                .checkbox(&mut k.engine_velocity, "engine_velocity")
                .changed();
            changed |= ui
                .add(egui::Slider::new(&mut k.evaluate_stride, 1..=4).text("evaluate_stride"))
                .changed();
            changed |= ui
                .add(
                    egui::Slider::new(&mut k.appearance_threshold, 0.01..=0.12)
                        .text("appearance_threshold"),
                )
                .changed();
            changed |= ui
                .add(
                    egui::Slider::new(&mut k.lighting_threshold, 0.01..=0.12)
                        .text("lighting_threshold"),
                )
                .changed();
            changed |= ui
                .add(
                    egui::Slider::new(&mut k.detail_threshold, 0.005..=0.08)
                        .text("detail_threshold"),
                )
                .changed();
        }
        if changed {
            self.knobs_dirty = true;
        }
        ui.horizontal(|ui| {
            let write = egui::Button::new(if self.knobs_dirty {
                "Write cfg *"
            } else {
                "Write cfg"
            });
            if ui.add_enabled(self.knobs.is_some(), write).clicked() {
                if let (Some(exe), Some(k)) = (self.exe(), self.knobs.clone()) {
                    if let Some(dir) = exe.parent() {
                        match feeder_cfg::save(dir, &k) {
                            Ok(()) => {
                                self.knobs_dirty = false;
                                self.log.push(LogLine::Ok(
                                    "Wrote dlss5-feed.cfg + FX uniforms (Feeder reloads ~60 frames / next launch)"
                                        .into(),
                                ));
                            }
                            Err(e) => self.log.push(LogLine::Fail(format!("{e:#}"))),
                        }
                    }
                }
            }
            if ui.button("Reload from disk").clicked() {
                self.reload_knobs_and_perf();
            }
        });
    }
}

/// The stores' own marks (Simple Icons, CC0 1.0), white PNGs tinted at paint time.
const STORE_ICON_PNG: [(Store, &[u8]); 6] = [
    (Store::Steam, include_bytes!("../assets/store-steam.png")),
    (Store::Xbox, include_bytes!("../assets/store-xbox.png")),
    (Store::Epic, include_bytes!("../assets/store-epic.png")),
    (Store::Gog, include_bytes!("../assets/store-gog.png")),
    (Store::Ea, include_bytes!("../assets/store-ea.png")),
    (
        Store::Ubisoft,
        include_bytes!("../assets/store-ubisoft.png"),
    ),
];

fn load_store_icons(ctx: &egui::Context) -> HashMap<Store, egui::TextureHandle> {
    STORE_ICON_PNG
        .iter()
        .filter_map(|(store, png)| {
            let img = image::load_from_memory(png).ok()?.to_rgba8();
            let (w, h) = img.dimensions();
            let ci =
                egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], img.as_raw());
            Some((
                *store,
                ctx.load_texture(
                    format!("store-{}", store.label()),
                    ci,
                    egui::TextureOptions::LINEAR,
                ),
            ))
        })
        .collect()
}

fn store_mark(
    ui: &egui::Ui,
    icons: &HashMap<Store, egui::TextureHandle>,
    r: egui::Rect,
    store: Store,
    color: Color32,
) {
    if let Some(tex) = icons.get(&store) {
        egui::Image::from_texture(tex)
            .fit_to_exact_size(r.size())
            .tint(color)
            .paint_at(ui, r);
    }
}

fn about_page(ui: &mut egui::Ui) {
    ui.label(RichText::new("About").font(t::sora(16.0)).color(t::TEXT));
    ui.label(
        RichText::new(concat!(
            "DLSS5oneclick v",
            env!("CARGO_PKG_VERSION"),
            " — one click for the leaked DLSS 5 neural-rendering build in any DX11/DX12 game."
        ))
        .font(t::plex(12.5))
        .color(t::TEXT_SOFT),
    );
    ui.add_space(6.0);
    ui.label(RichText::new("Everything it installs is downloaded from the projects that made it. Credits and sources:").font(t::plex(12.0)).color(t::TEXT_MUTED));
    for (name, url) in [
        ("crosire — ReShade", "https://reshade.me"),
        (
            "clshortfuse and the RenoDX community",
            "https://github.com/clshortfuse/renodx",
        ),
        (
            "jlrouzies-fr — DLSS5-Feeder",
            "https://github.com/jlrouzies-fr/DLSS5-Feeder",
        ),
        (
            "umar-afzaal — LumeniteFX",
            "https://github.com/umar-afzaal/LumeniteFX",
        ),
        (
            "RankFTW — rhi-repo (DLSS 5 add-on and NVIDIA runtimes)",
            "https://github.com/RankFTW/rhi-repo",
        ),
        (
            "NIGos — dlss5-bridge",
            "https://github.com/NIGos/dlss5-bridge",
        ),
        (
            "Dagherbou — OptiScaler_DLSSNR",
            "https://github.com/Dagherbou/OptiScaler_DLSSNR",
        ),
        (
            "praydog — REFramework",
            "https://github.com/praydog/REFramework",
        ),
        (
            "Source, issues and releases",
            "https://github.com/faisalkindi/DLSS5oneclick",
        ),
    ] {
        ui.hyperlink_to(
            RichText::new(name).font(t::plex(12.0)).color(t::TEXT_OFF),
            url,
        );
    }
}

impl eframe::App for App {
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        storage.set_string("exe", self.exe_text.clone());
        storage.set_string("skip_version", self.skipped_version.clone());
        storage.set_string(
            "tip_dismissed",
            if self.tip_dismissed { "1" } else { "0" }.into(),
        );
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.pump();
        self.pump_renodx();
        if let Some(i) = self.pending_refresh.take() {
            self.refresh_one(i, ui.ctx());
        }
        self.step_update_queue();
        if let Some(rx) = &self.meta_one_rx {
            if let Ok((i, m)) = rx.try_recv() {
                if let Some(g) = self.games.get(i) {
                    let mut cache = load_meta_cache();
                    cache.insert(cache_key(&g.dir), m.clone());
                    save_meta_cache(&cache);
                }
                self.meta.insert(i, m);
                self.meta_one_rx = None;
            }
        }
        self.maybe_recheck_update();
        if self.running
            || !self.update_queue.is_empty()
            || matches!(self.renodx, RenodxLookup::Pending)
        {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }

        let (ok_status, mut problems, complete) = match &self.status {
            Some(Ok(s)) => (Some(s.clone()), s.problems.clone(), s.complete()),
            Some(Err(e)) => (None, vec![e.clone()], false),
            None => (None, vec![], false),
        };

        // A Vulkan game blocks the ReShade engine only; OptiScaler reaches it (#46).
        if self.engine != Engine::Opti {
            if let Some(p) = ok_status
                .as_ref()
                .and_then(game::GameStatus::reshade_engine_problem)
            {
                problems.push(p);
            }
        }
        self.pump_library(ui.ctx());
        if self.scanning || self.poster_rx.is_some() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(120));
        }

        // ── top ribbon: logo · Games / Setup / About · status ────────
        egui::Panel::top("ribbon")
            .frame(
                Frame::new()
                    .fill(t::HEADER)
                    .inner_margin(Margin {
                        left: 20,
                        right: 24,
                        top: 10,
                        bottom: 10,
                    })
                    .stroke(Stroke::new(1.0, t::BORDER)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(30.0), egui::Sense::hover());
                    logo::paint_mark(ui.painter(), rect, t::ACCENT, t::BG);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.label(RichText::new("DLSS 5").font(t::sora(16.0)).color(t::TEXT));
                        ui.label(
                            RichText::new("ONECLICK")
                                .font(t::plex_semibold(9.0))
                                .color(t::TEXT_MUTED),
                        );
                    });
                    ui.add_space(22.0);
                    let setup_enabled = self.resolved_exe.is_some();
                    for (page, label, enabled) in [
                        (Page::Games, "Games", true),
                        (Page::Setup, "Setup", setup_enabled),
                        (Page::Settings, "Settings", true),
                        (Page::About, "About", true),
                    ] {
                        let active = self.page == page;
                        let galley = ui.painter().layout_no_wrap(
                            label.to_owned(),
                            t::plex_medium(13.5),
                            t::TEXT,
                        );
                        let size = Vec2::new(galley.size().x + 32.0, 36.0);
                        let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
                        if active {
                            ui.painter()
                                .rect_filled(rect, CornerRadius::same(10), t::TILE);
                            ui.painter().rect_stroke(
                                rect,
                                CornerRadius::same(10),
                                Stroke::new(1.0, t::BORDER_STRONG),
                                StrokeKind::Inside,
                            );
                        } else if resp.hovered() && enabled {
                            ui.painter()
                                .rect_filled(rect, CornerRadius::same(10), t::PANEL);
                        }
                        let color = if !enabled {
                            t::TEXT_DIM
                        } else if active {
                            t::TEXT
                        } else {
                            t::TEXT_OFF
                        };
                        ui.painter()
                            .galley(rect.center() - galley.size() / 2.0, galley, color);
                        if page == Page::Games && !self.games.is_empty() {
                            ui.painter().circle_filled(
                                rect.right_top() + Vec2::new(-9.0, 9.0),
                                2.5,
                                t::ACCENT,
                            );
                        }
                        if resp.clicked() && enabled {
                            self.page = page;
                        }
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        // ── Ko-fi (rightmost) ────────────────────
                        if self.kofi_icon.is_none() {
                            self.kofi_icon =
                                image::load_from_memory(include_bytes!("../assets/kofi.png"))
                                    .ok()
                                    .map(|i| {
                                        let i = i.to_rgba8();
                                        let (w, h) = i.dimensions();
                                        ui.ctx().load_texture(
                                            "kofi",
                                            egui::ColorImage::from_rgba_unmultiplied(
                                                [w as usize, h as usize],
                                                i.as_raw(),
                                            ),
                                            egui::TextureOptions::LINEAR,
                                        )
                                    });
                        }
                        let label = "Buy me a Cup of Coffee";
                        let galley = ui.painter().layout_no_wrap(
                            label.to_owned(),
                            t::plex_semibold(12.5),
                            Color32::WHITE,
                        );
                        let size = Vec2::new(galley.size().x + 46.0, 36.0);
                        let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
                        let fill = if resp.hovered() {
                            Color32::from_rgb(0xff, 0x74, 0x71)
                        } else {
                            KOFI_RED
                        };
                        ui.painter().rect_filled(rect, CornerRadius::same(10), fill);
                        if let Some(tex) = &self.kofi_icon {
                            let icon = egui::Rect::from_center_size(
                                rect.left_center() + Vec2::new(20.0, 0.0),
                                Vec2::splat(18.0),
                            );
                            egui::Image::from_texture(tex)
                                .fit_to_exact_size(icon.size())
                                .paint_at(ui, icon);
                        }
                        ui.painter().galley(
                            egui::pos2(rect.left() + 36.0, rect.center().y - galley.size().y / 2.0),
                            galley,
                            Color32::WHITE,
                        );
                        if resp
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            ui.ctx().open_url(egui::OpenUrl::new_tab(KOFI_URL));
                        }
                        // In a narrow window these used to be drawn over the
                        // page tabs — "About" and "Ready" on the same pixels.
                        // Decoration goes first, the tabs stay reachable (#64).
                        if ui.available_width() > 90.0 {
                            chip(
                                ui,
                                concat!("v", env!("CARGO_PKG_VERSION")),
                                t::TEXT_DIM,
                                false,
                            );
                        }
                        if ui.available_width() > 130.0 {
                            chip(ui, "LEAKED BUILD", t::ACCENT, true);
                        }
                        if ui.available_width() > 64.0 {
                            let (r, _) =
                                ui.allocate_exact_size(Vec2::new(64.0, 20.0), egui::Sense::hover());
                            ui.painter().circle_filled(
                                r.left_center() + Vec2::new(5.0, 0.0),
                                3.5,
                                t::ACCENT,
                            );
                            ui.painter().text(
                                r.left_center() + Vec2::new(14.0, 0.0),
                                egui::Align2::LEFT_CENTER,
                                "Ready",
                                t::plex_semibold(12.0),
                                t::TEXT,
                            );
                        }
                    });
                });
            });

        self.pump_update();
        match self.update.clone() {
            UpdateState::Idle => {}
            UpdateState::Available(av) => {
                egui::Panel::top("update_bar")
                    .frame(
                        Frame::new()
                            .fill(t::TILE)
                            .inner_margin(Margin {
                                left: 18,
                                right: 28,
                                top: 8,
                                bottom: 8,
                            })
                            .stroke(Stroke::new(1.0, t::BORDER)),
                    )
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            ui.label(
                                RichText::new(format!(
                                    "Version {} is available (you have {}).",
                                    av.version,
                                    update::CURRENT
                                ))
                                .font(t::plex_medium(12.5))
                                .color(t::TEXT),
                            );
                            let upd = egui::Button::new(
                                RichText::new("Update")
                                    .font(t::plex_semibold(12.5))
                                    .color(t::BG),
                            )
                            .fill(t::ACCENT)
                            .stroke(Stroke::NONE)
                            .corner_radius(CornerRadius::same(6));
                            if ui.add(upd).clicked() {
                                self.start_update_download(av.clone());
                            }
                            if ui.button("Later").clicked() {
                                self.update = UpdateState::Idle;
                            }
                            if ui.button("Skip this version").clicked() {
                                self.skipped_version = av.version.clone();
                                self.update = UpdateState::Idle;
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.hyperlink_to(
                                    RichText::new("release notes").font(t::plex(11.5)),
                                    format!(
                                        "https://github.com/{}/releases/tag/{}",
                                        update::REPO,
                                        av.tag
                                    ),
                                );
                            });
                        });
                    });
            }
            UpdateState::Downloading(pct, msg) => {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(100));
                egui::Panel::top("update_bar")
                    .frame(
                        Frame::new()
                            .fill(t::TILE)
                            .inner_margin(Margin {
                                left: 18,
                                right: 28,
                                top: 8,
                                bottom: 8,
                            })
                            .stroke(Stroke::new(1.0, t::BORDER)),
                    )
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(format!("Updating: {pct}% {msg}"))
                                .font(t::plex(12.0))
                                .color(t::TEXT_MUTED),
                        );
                    });
            }
            UpdateState::Restarting => {
                egui::Panel::top("update_bar")
                    .frame(
                        Frame::new()
                            .fill(t::TILE)
                            .inner_margin(Margin {
                                left: 18,
                                right: 28,
                                top: 8,
                                bottom: 8,
                            })
                            .stroke(Stroke::new(1.0, t::BORDER)),
                    )
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new("Updated. Restarting...")
                                .font(t::plex(12.0))
                                .color(t::ACCENT),
                        );
                    });
            }
            UpdateState::Failed(e) => {
                egui::Panel::top("update_bar")
                    .frame(
                        Frame::new()
                            .fill(t::TILE)
                            .inner_margin(Margin {
                                left: 18,
                                right: 28,
                                top: 8,
                                bottom: 8,
                            })
                            .stroke(Stroke::new(1.0, t::BORDER)),
                    )
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("Update failed: {e}"))
                                    .font(t::plex(12.0))
                                    .color(t::DANGER),
                            );
                            if ui.button("Dismiss").clicked() {
                                self.update = UpdateState::Idle;
                            }
                        });
                    });
            }
        }

        if !self.tip_dismissed {
            egui::Panel::top("first_run_tip")
                .frame(
                    Frame::new()
                        .fill(t::TILE)
                        .inner_margin(Margin {
                            left: 18,
                            right: 18,
                            top: 10,
                            bottom: 10,
                        })
                        .stroke(Stroke::new(1.0, t::BORDER)),
                )
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        // The button is drawn after the text but sits on top of
                        // it: reserve its width first, or the wrapped last line
                        // runs underneath it (#77).
                        let tip_w = (ui.available_width() - 92.0).max(120.0);
                        ui.vertical(|ui| {
                            ui.set_max_width(tip_w);
                            ui.label(
                                RichText::new("Quick tip")
                                    .font(t::plex_semibold(13.0))
                                    .color(t::TEXT),
                            );
                            ui.label(
                                RichText::new(
                                    "This tool installs ReShade + DLSS5-Feeder + neural DLSS for games that ship without DLSS. \
                                     After Install: in-game press Home → Add-ons tab → enable DLSS 5 Neural Rendering. \
                                     Use Settings to seed Feeder defaults on the next Install.",
                                )
                                .font(t::plex(12.0))
                                .color(t::TEXT_SOFT),
                            );
                        });
                        ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
                            if ui.button("Got it").clicked() {
                                self.tip_dismissed = true;
                            }
                        });
                    });
                });
        }

        egui::CentralPanel::default()
            .frame(Frame::new().fill(t::PANEL).inner_margin(Margin {
                left: 24,
                right: 28,
                top: 18,
                bottom: 14,
            }))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 12.0;
                match self.page {
                    Page::Games => {
                        self.games_page(ui);
                        return;
                    }
                    Page::Settings => {
                        // Same fix Setup got: on a 768 px screen the Save /
                        // Apply / Reset row is below the edge, and there was no
                        // way to reach it (#64).
                        egui::ScrollArea::both()
                            .auto_shrink([false, false])
                            .show(ui, |ui| self.settings_page(ui));
                        return;
                    }
                    Page::About => {
                        about_page(ui);
                        ui.add_space(10.0);
                        let busy = self.update_rx.is_some()
                            || !matches!(self.update, UpdateState::Idle);
                        let btn = egui::Button::new(
                            RichText::new("Check for updates")
                                .font(t::plex_medium(12.5))
                                .color(t::TEXT),
                        )
                        .fill(Color32::TRANSPARENT)
                        .stroke(Stroke::new(1.0, t::BORDER_STRONG))
                        .corner_radius(CornerRadius::same(8))
                        .min_size(Vec2::new(150.0, 34.0));
                        if ui.add_enabled(!busy, btn).clicked() {
                            // An explicit check also clears a skipped version:
                            // asking is asking.
                            self.skipped_version.clear();
                            self.checked_manually = true;
                            self.start_update_check();
                        }
                        if self.checked_manually
                            && matches!(self.update, UpdateState::Idle)
                            && self.update_rx.is_none()
                        {
                            ui.label(
                                RichText::new(concat!(
                                    "You are on the newest release (v",
                                    env!("CARGO_PKG_VERSION"),
                                    ")."
                                ))
                                .font(t::plex(12.0))
                                .color(t::TEXT_MUTED),
                            );
                        }
                        return;
                    }
                    Page::Setup => {}
                }
                // Everything below scrolls: on a 768 px-tall screen the button row
                // and the log fell off the bottom with no way to reach them (#64).
                egui::ScrollArea::both()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 12.0;
                // The setup panel was designed at 720 px; keep it from stretching,
                // and give it that width to lay out in even when the window is
                // narrower — the scroll area is what makes the rest reachable (#64).
                ui.set_max_width(860.0);
                ui.set_min_width(720.0);

                // ── path row ──────────────────────────────────────
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let btn_w = 2.0 * 96.0 + 8.0;
                    let field_w = ui.available_width() - btn_w - 8.0;
                    Frame::new()
                        .fill(t::BG)
                        .stroke(Stroke::new(1.0, t::BORDER_STRONG))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(12, 0))
                        .show(ui, |ui| {
                            ui.set_min_height(40.0);
                            ui.set_width(field_w - 24.0);
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                let r = ui.add(
                                    egui::TextEdit::singleline(&mut self.exe_text)
                                        .frame(Frame::NONE)
                                        .font(t::mono(12.0))
                                        .text_color(t::TEXT_SOFT)
                                        .hint_text(RichText::new("Game folder or the game's .exe").color(t::TEXT_DIM))
                                        .desired_width(f32::INFINITY),
                                );
                                if r.changed() {
                                    self.refresh();
                                }
                            });
                        });
                    let start_dir = self.exe().and_then(|p| p.parent().map(|d| d.to_path_buf()));
                    if ui.add_sized([96.0, 40.0], egui::Button::new("Game folder…")).clicked() {
                        let mut dlg = rfd::FileDialog::new().set_title("Pick the game's install folder");
                        if let Some(d) = &start_dir { dlg = dlg.set_directory(d); }
                        if let Some(p) = dlg.pick_folder() {
                            self.exe_text = p.to_string_lossy().into_owned();
                            self.refresh();
                        }
                    }
                    if ui.add_sized([96.0, 40.0], egui::Button::new("Exe…")).clicked() {
                        let mut dlg = rfd::FileDialog::new().add_filter("Executables", &["exe", "bin"]);
                        if let Some(d) = &start_dir { dlg = dlg.set_directory(d); }
                        if let Some(p) = dlg.pick_file() {
                            self.exe_text = p.to_string_lossy().into_owned();
                            self.refresh();
                        }
                    }
                });

                // ── game exe line ─────────────────────────────────
                if let Some(exe) = self.resolved_exe.clone() {
                    let base = self.input_path();
                    let short = |p: &PathBuf| -> String {
                        p.strip_prefix(&base)
                            .map(|r| r.to_string_lossy().into_owned())
                            .unwrap_or_else(|_| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
                    };
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.label(RichText::new("Game exe").font(t::plex(12.0)).color(t::TEXT_MUTED));
                        if self.candidates.len() > 1 {
                            let mut pick = exe.clone();
                            egui::ComboBox::from_id_salt("exe_pick")
                                .selected_text(RichText::new(short(&pick)).font(t::mono(11.5)))
                                .show_ui(ui, |ui| {
                                    for c in &self.candidates {
                                        ui.selectable_value(&mut pick, c.clone(), short(c));
                                    }
                                });
                            if pick != exe {
                                self.resolved_exe = Some(pick);
                                self.inspect_resolved();
                            }
                        } else {
                            chip(ui, &short(&exe), t::TEXT_SOFT, false);
                        }
                        if let Some(s) = &ok_status {
                            ui.label(
                                RichText::new(format!(
                                    "{}-bit · {}{}",
                                    s.bitness,
                                    s.api.label(),
                                    s.gpu.as_ref().map(|(g, t)| format!(" · {} ({})", g.name, t.label())).unwrap_or_default()
                                ))
                                    .font(t::plex(12.0))
                                    .color(t::TEXT_DIM),
                            );
                            // Path: what was detected, overridable — a stray nvngx_dlss.dll
                            // reads as native DLSS, and #19 wanted a switch.
                            let mut choice = game::mode_override();
                            let name = |m: Option<game::Mode>| match m {
                                None => match s.mode_detected {
                                    game::Mode::Native => {
                                        "Auto: native DLSS · renodx hooks game (Feeder Optimize N/A)"
                                    }
                                    game::Mode::Feeder => "Auto: no DLSS · Feeder path + Optimize",
                                },
                                Some(game::Mode::Native) => {
                                    "Force native DLSS (Feeder Optimize N/A)"
                                }
                                Some(game::Mode::Feeder) => "Force no-DLSS (Feeder + Optimize)",
                            };
                            let before = choice;
                            egui::ComboBox::from_id_salt("mode_pick")
                                .selected_text(RichText::new(name(choice)).font(t::plex(12.0)).color(t::TEXT_SOFT))
                                .show_ui(ui, |ui| {
                                    for m in [None, Some(game::Mode::Feeder), Some(game::Mode::Native)] {
                                        ui.selectable_value(&mut choice, m, name(m));
                                    }
                                });
                            if choice != before && !self.running {
                                game::set_mode_override(choice);
                                self.save_overrides();
                                self.inspect_resolved();
                            }
                            // API: same idea. Unknown is assumed DX12, and a
                            // DX11 game read that way never gets the bridge.
                            let mut api = game::api_override();
                            let api_name = |a: Option<game::Api>| match a {
                                None => match s.api_detected {
                                    game::Api::Unknown => "Auto: API unknown, assuming DX12",
                                    game::Api::Dx11 => "Auto: DX11",
                                    game::Api::Dx12 => "Auto: DX12",
                                    game::Api::Dx9 => "Auto: DX9",
                                    game::Api::Dx10 => "Auto: DX10",
                                    game::Api::Vulkan => "Auto: Vulkan",
                                },
                                Some(game::Api::Dx11) => "Force DX11",
                                Some(_) => "Force DX12",
                            };
                            let api_before = api;
                            egui::ComboBox::from_id_salt("api_pick")
                                .selected_text(RichText::new(api_name(api)).font(t::plex(12.0)).color(t::TEXT_SOFT))
                                .show_ui(ui, |ui| {
                                    for a in [None, Some(game::Api::Dx11), Some(game::Api::Dx12)] {
                                        ui.selectable_value(&mut api, a, api_name(a));
                                    }
                                });
                            if api != api_before && !self.running {
                                game::set_api_override(api);
                                self.save_overrides();
                                self.inspect_resolved();
                            }
                        }
                    });
                }
                for p in &problems {
                    ui.label(
                        RichText::new(text::tidy(p))
                            .font(t::plex(12.0))
                            .color(t::DANGER),
                    );
                }
                if ok_status
                    .as_ref()
                    .is_some_and(|s| s.needs_dgvoodoo() && problems.is_empty())
                {
                    ui.label(
                        RichText::new(
                            "DirectX 9: Install will download dgVoodoo 2.87.5 into the game folder \
                             first (official GitHub release → d3d9.dll + dgVoodoo.conf), then continue \
                             with ReShade / Feeder. / DirectX 9: Install сначала скачает dgVoodoo 2.87.5 \
                             в папку игры, затем продолжит установку.",
                        )
                        .font(t::plex(12.0))
                        .color(t::TEXT_SOFT),
                    );
                }
                if let Some(s) = &ok_status {
                    let mut caps: Vec<&str> = Vec::new();
                    if s.mode == game::Mode::Native {
                        caps.push("Native DLSS (Feeder Optimize N/A)");
                    }
                    if s.rt_likely {
                        caps.push("RT-likely");
                    }
                    if s.re_engine {
                        caps.push("RE Engine");
                    }
                    if s.unreal_likely {
                        caps.push("Unreal-likely");
                    }
                    if s.unity_likely {
                        caps.push("Unity-likely");
                    }
                    if s.api == game::Api::Dx12 && s.mode == game::Mode::Feeder {
                        caps.push("DX12 Feeder (Optimize, no OFA)");
                    }
                    if !caps.is_empty() {
                        ui.label(
                            RichText::new(format!("Caps: {}", caps.join(" · ")))
                                .font(t::plex(11.5))
                                .color(t::TEXT_MUTED),
                        );
                    }
                }
                // Remote Desktop hands the session a virtual display adapter, so the
                // real card is invisible and the check refuses a machine that would
                // work locally (#3). Same shape of escape hatch as the anti-cheat one.
                if self
                    .status
                    .as_ref()
                    .and_then(|r| r.as_ref().ok())
                    .is_some_and(|s| s.problems.iter().any(|p| p.starts_with("GPU is ")))
                    || game::skip_gpu_check()
                {
                    let mut on = game::skip_gpu_check();
                    let cb = egui::Checkbox::new(
                        &mut on,
                        RichText::new(
                            "That is not the card I game on \u{2014} Remote Desktop, a virtual display, or a misread. Check anyway, at my own risk",
                        )
                        .font(t::plex(11.5))
                        .color(t::TEXT_SOFT),
                    );
                    if ui.add_enabled(!self.running, cb).changed() {
                        game::set_skip_gpu_check(on);
                        self.inspect_resolved();
                    }
                }
                // ── the setup this game gets ─────────────────────
                // One line saying what Install will do and why; everything that
                // could change it lives under Advanced, closed by default.
                if let Some(g) = &ok_status {
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.label(
                            RichText::new("SETUP")
                                .font(t::plex_semibold(11.0))
                                .color(t::TEXT_MUTED),
                        );
                        let hand = setup::hand_label(g);
                        match setup::current(g) {
                            _ if hand.is_some() => {
                                ui.label(
                                    RichText::new(format!(
                                        "chosen by hand: {}",
                                        hand.clone().unwrap_or_default()
                                    ))
                                    .font(t::plex_medium(13.0))
                                    .color(t::TEXT_SOFT),
                                );
                            }
                            Some(p) if !self.advanced => {
                                ui.label(
                                    RichText::new(setup::label(&p))
                                        .font(t::plex_medium(13.0))
                                        .color(t::TEXT),
                                );
                                let n = setup::ladder(g).len();
                                if n > 1 {
                                    ui.label(
                                        RichText::new(format!(
                                            "option {} of {n}",
                                            setup::level(g) + 1
                                        ))
                                        .font(t::plex(11.0))
                                        .color(t::TEXT_DIM),
                                    );
                                }
                            }
                            Some(_) => {
                                ui.label(
                                    RichText::new("chosen by hand below (Advanced)")
                                        .font(t::plex_medium(13.0))
                                        .color(t::TEXT_SOFT),
                                );
                            }
                            None => {
                                ui.label(
                                    RichText::new("none of this tool's setups fits this game")
                                        .font(t::plex_medium(13.0))
                                        .color(t::WARN),
                                );
                            }
                        }
                    });
                    ui.label(
                        RichText::new(setup::reason(g))
                            .font(t::plex(11.0))
                            .color(t::TEXT_DIM),
                    );
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        // Offered once something is installed: the answer to
                        // "it did not work" is the next rung, not a menu.
                        if g.complete() && !self.advanced {
                            if let Some((_, pv)) = setup::previous(g) {
                                let b = egui::Button::new(
                                    RichText::new(format!(
                                        "Go back to the previous setup: {}",
                                        setup::label(&pv)
                                    ))
                                    .font(t::plex_medium(12.0))
                                    .color(t::TEXT_SOFT),
                                )
                                .stroke(Stroke::new(1.0, t::BORDER_STRONG))
                                .corner_radius(CornerRadius::same(8));
                                if ui.add_enabled(!self.running, b).clicked() {
                                    self.try_previous_setup();
                                }
                            }
                            if let Some((_, nx)) = setup::next(g) {
                                let b = egui::Button::new(
                                    RichText::new(format!(
                                        "Not working? Try the next setup: {}",
                                        setup::label(&nx)
                                    ))
                                    .font(t::plex_medium(12.0))
                                    .color(t::TEXT_SOFT),
                                )
                                .stroke(Stroke::new(1.0, t::BORDER_STRONG))
                                .corner_radius(CornerRadius::same(8));
                                if ui.add_enabled(!self.running, b).clicked() {
                                    self.try_next_setup();
                                }
                            }
                        }
                        let hand = setup::hand_chosen(g);
                        // A real button in text the app's font can draw: the
                        // arrow glyphs came out as empty boxes, and a frameless
                        // grey label did not read as clickable.
                        let adv = egui::Button::new(
                            RichText::new(if self.advanced && !hand {
                                "Hide advanced options (back to the automatic setup)"
                            } else if self.advanced {
                                "Advanced options (this setup was chosen by hand)"
                            } else {
                                "Show advanced options"
                            })
                            .font(t::plex_medium(12.0))
                            .color(t::TEXT_SOFT),
                        )
                        .stroke(Stroke::new(1.0, t::BORDER_STRONG))
                        .corner_radius(CornerRadius::same(8));
                        // A setup picked by hand has no automatic one to go back
                        // to: Advanced stays open for it.
                        if ui.add_enabled(!self.running && !hand, adv).clicked() {
                            self.advanced = !self.advanced;
                            // Remembered for the next game and the next start (#77).
                            self.settings.advanced_open = self.advanced;
                            let _ = self.settings.save();
                            if !self.advanced {
                                // Closing Advanced returns to the picker's
                                // setup and the game's own options.
                                self.load_game_options();
                                self.sync_setup(false);
                            }
                        }
                    });
                }
                if self.advanced && self.engine == Engine::ReShade {
                    // 6.9.x stopped loading add-ons for some users; installs stay
                    // on 6.8.0 unless this is ticked (#169). Saved: all games.
                    let mut newest = self.settings.reshade_newest;
                    let cb = egui::Checkbox::new(
                        &mut newest,
                        RichText::new(
                            "ReShade: install the newest build from reshade.me instead of 6.8.0 \u{2014} 6.9 and later stopped loading the add-ons for some people",
                        )
                        .font(t::plex(11.5))
                        .color(t::TEXT_SOFT),
                    );
                    if ui.add_enabled(!self.running, cb).changed() {
                        self.settings.reshade_newest = newest;
                        let _ = self.settings.save();
                    }
                }
                if self.advanced
                    && self.engine == Engine::ReShade
                    && !self.upstream_on
                    && (self.consumer == installer::Consumer::Dlss5
                        || ok_status.as_ref().is_some_and(|s| s.mode == game::Mode::Feeder || s.is32()))
                {
                    // Driver 616.64 faults inside NGX with newer add-on builds;
                    // the classic one is the way through there (#69).
                    let mut on = self.renodx_classic;
                    let cb = egui::Checkbox::new(
                        &mut on,
                        RichText::new(
                            "DLSS 5 add-on: install the classic build (4.55) \u{2014} for a black screen, crash or driver reset",
                        )
                        .font(t::plex(11.5))
                        .color(t::TEXT_SOFT),
                    );
                    if ui.add_enabled(!self.running, cb).changed() {
                        self.renodx_classic = on;
                    }
                    let mut steady = self.renodx_steady;
                    let cb = egui::Checkbox::new(
                        &mut steady,
                        RichText::new(
                            "DLSS 5 add-on: install 4.70 instead of the newest build \u{2014} the last one with Enable Upscaling; the newer builds broke some games",
                        )
                        .font(t::plex(11.5))
                        .color(t::TEXT_SOFT),
                    );
                    if ui
                        .add_enabled(!self.running && !self.renodx_classic, cb)
                        .changed()
                    {
                        self.renodx_steady = steady;
                    }
                    // Saved with the settings: it applies to every game (#77).
                    let mut stable = self.settings.renodx_stable_only;
                    let cb = egui::Checkbox::new(
                        &mut stable,
                        RichText::new(
                            "DLSS 5 add-on: stable builds only \u{2014} skip release candidates (8.5.0-rc and similar test builds) when installing or updating to the newest build",
                        )
                        .font(t::plex(11.5))
                        .color(t::TEXT_SOFT),
                    );
                    if ui
                        .add_enabled(!self.running && !self.renodx_classic && !self.renodx_steady, cb)
                        .changed()
                    {
                        self.settings.renodx_stable_only = stable;
                        let _ = self.settings.save();
                    }
                }
                // RTX 40 multi-frame generation on the ReShade route: a single
                // MIT add-on, in-memory only. OptiScaler's own built-in unlock
                // reported "DLSSG not patched: capability not matched" on the
                // reporter's machine while this one reached 6X (#83).
                if self.advanced
                    && self.engine == Engine::ReShade
                    && ok_status.as_ref().is_some_and(|s| !s.is32())
                    && ok_status
                        .as_ref()
                        .and_then(|s| s.gpu.as_ref())
                        .is_some_and(|(_, t)| *t == crate::gpu::Tier::Rtx40)
                {
                    let mut on = self.ada_mfg;
                    let cb = egui::Checkbox::new(
                        &mut on,
                        RichText::new(
                            "Unlock RTX 40 multi-frame generation (3X and above, up to 6X) \u{2014} the game must have frame generation of its own",
                        )
                        .font(t::plex(11.5))
                        .color(t::TEXT_SOFT),
                    );
                    if ui
                        .add_enabled(!self.running && !self.rtxmfg_with, cb)
                        .changed()
                    {
                        self.ada_mfg = on;
                    }
                }
                if let Some(ac) = ok_status.as_ref().and_then(|s| s.anticheat) {
                    let mut on = game::ignore_anticheat();
                    let label = if ac == "Easy Anti-Cheat" {
                        format!(
                            "{ac} is switched off for single-player ({}=1 set as a Windows user variable, game started again after) — install anyway, at my own risk",
                            game::EAC_NULL_CLIENT_ENV
                        )
                    } else {
                        format!(
                            "{ac} is switched off for offline play in this game (GTA V: BattlEye unticked in the Rockstar Games Launcher, or -nobattleye) — install anyway, at my own risk"
                        )
                    };
                    let cb = egui::Checkbox::new(&mut on, RichText::new(label).font(t::plex(11.5)).color(t::TEXT_SOFT));
                    if ui.add_enabled(!self.running, cb).changed() {
                        game::set_ignore_anticheat(on);
                        self.inspect_resolved();
                    }
                }

                if self.advanced {
                // ── engine chooser ───────────────────────────────
                let native = ok_status.as_ref().is_some_and(|s| s.mode == game::Mode::Native);
                // A Radeon has no NGX: AMDNR's OptiScaler build is its only setup.
                let amd = ok_status.as_ref().is_some_and(|s| s.amd());
                if amd && native {
                    self.engine = Engine::Opti;
                } else if !native && self.engine == Engine::Opti {
                    self.engine = Engine::ReShade;
                }
                // The AIO is a 64-bit ReShade add-on: no 32-bit build is wired
                // here, and ReShade cannot reach a Vulkan game from dxgi.dll.
                let aio_ok = ok_status
                    .as_ref()
                    .is_some_and(|s| !s.is32() && s.reshade_engine_problem().is_none())
                    && !amd;
                if !aio_ok && self.engine == Engine::Aio {
                    self.engine = Engine::ReShade;
                }
                ui.add_space(6.0);
                Frame::new()
                    .stroke(Stroke::new(1.0, t::BORDER))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin { left: 12, right: 12, top: 10, bottom: 10 })
                    .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(
                        RichText::new("MULTI-FRAME GENERATION")
                            .font(t::plex_semibold(11.0))
                            .color(t::TEXT_MUTED),
                    );
                    // Multi-frame generation without DLSS 5: dashdogy's RTXMFG as
                    // one DLL, no ReShade. It takes the place of the cards above.
                    let mfg_ok = ok_status
                        .as_ref()
                        .is_some_and(|s| !s.is32() && game::rtxmfg_proxy_name(s.api).is_some());
                    if !mfg_ok && self.engine == Engine::Mfg {
                        self.engine = Engine::ReShade;
                    }
                    // ReShade and the RTX 40 MFG add-on alone: 64-bit games
                    // ReShade can reach.
                    let addon_ok = ok_status
                        .as_ref()
                        .is_some_and(|s| !s.is32() && s.reshade_engine_problem().is_none());
                    if !addon_ok && self.engine == Engine::MfgAddon {
                        self.engine = Engine::ReShade;
                    }
                    ui.add_space(6.0);
                    {
                        let mut only = self.engine == Engine::Mfg;
                        let cb = egui::Checkbox::new(
                            &mut only,
                            RichText::new(
                                "Multi-frame generation only \u{00b7} experimental: install Universal RTXMFG (dashdogy) and nothing else, no DLSS 5 and no ReShade. The game must have DLSS Frame Generation of its own; Backspace opens its menu",
                            )
                            .font(t::plex(11.5))
                            .color(t::TEXT_SOFT),
                        );
                        if ui.add_enabled(mfg_ok && !self.running, cb).changed() {
                            self.engine = if only {
                                self.engine_before_mfg.get_or_insert(self.engine);
                                Engine::Mfg
                            } else {
                                self.engine_before_mfg.take().unwrap_or(Engine::ReShade)
                            };
                        }
                        if !mfg_ok {
                            ui.label(
                                RichText::new("64-bit DirectX 11/12 and Vulkan games only.")
                                    .font(t::plex(11.0))
                                    .color(t::TEXT_DIM),
                            );
                        }
                    }
                    {
                        let mut only = self.engine == Engine::MfgAddon;
                        let cb = egui::Checkbox::new(
                            &mut only,
                            RichText::new(
                                "RTX 40 multi-frame generation add-on only (mavismmg): ReShade and that add-on, no DLSS 5. The game must have DLSS Frame Generation of its own",
                            )
                            .font(t::plex(11.5))
                            .color(t::TEXT_SOFT),
                        );
                        if ui.add_enabled(addon_ok && !self.running, cb).changed() {
                            self.engine = if only {
                                self.engine_before_mfg.get_or_insert(self.engine);
                                Engine::MfgAddon
                            } else {
                                self.engine_before_mfg.take().unwrap_or(Engine::ReShade)
                            };
                        }
                    }
                    // The same DLL beside DLSS 5, under a name of its own, for
                    // games where the OptiScaler build's built-in unlock does not
                    // take. The two unlocks cannot share a game, so the build's own
                    // tick is greyed out while this one is on.
                    if mfg_ok && !matches!(self.engine, Engine::Mfg | Engine::MfgAddon) {
                        let mut on = self.rtxmfg_with;
                        let cb = egui::Checkbox::new(
                            &mut on,
                            RichText::new(
                                "Also install Universal RTXMFG (dashdogy) beside DLSS 5 for multi-frame generation \u{00b7} experimental. Replaces the build's own RTX 40 unlock; the game must have DLSS Frame Generation of its own",
                            )
                            .font(t::plex(11.5))
                            .color(t::TEXT_SOFT),
                        );
                        if ui.add_enabled(!self.running, cb).changed() {
                            self.rtxmfg_with = on;
                            if on {
                                self.ada_mfg = false;
                            }
                        }
                    }
                    });
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.label(
                        RichText::new("INSTALL ENGINE")
                            .font(t::plex_semibold(11.0))
                            .color(t::TEXT_MUTED),
                    );
                    ui.label(
                        RichText::new(if native {
                            "— three ways to run DLSS 5 in this game, pick one"
                        } else {
                            "— this game has no DLSS of its own: the ReShade path, or the standalone AIO"
                        })
                        .font(t::plex(11.0))
                        .color(t::TEXT_DIM),
                    );
                });
                {
                    let gap = 8.0;
                    let row_w = ui.available_width();
                    // Three cards on one row when the window is wide enough
                    // for their text; a full-width third card below otherwise.
                    // The wide card left half the row empty (#77).
                    // Each card needs about 480 px for its two lines beside
                    // the pill; at 1172 px three-up wrapped the third card's
                    // text past its bottom edge (#77).
                    let three_up = row_w >= 1500.0;
                    let cols = if three_up { 3.0 } else { 2.0 };
                    let col_w = ((row_w - gap * (cols - 1.0)) / cols).floor();
                    let reshade_title = "ReShade + DLSS 5 add-on";
                    let reshade_lines = ["The default. Works in every supported game.", "In game: Home → Add-ons → DLSS 5 Neural Rendering."];
                    let reshade_note = if amd {
                        "Needs an NVIDIA RTX card."
                    } else {
                        ""
                    };
                    let opti_title = if amd {
                        "AMDNR (OptiScaler, neural rendering on Radeon)"
                    } else {
                        "OptiScaler (built-in NR pass)"
                    };
                    let opti_lines = if amd {
                        ["3zwr1's build, about 1 GB. RX 7000 / 9000, a game with its own DLSS.", "In game: Insert opens the AMDNR menu, Home switches it on and off."]
                    } else {
                        ["Dagherbou's fork, no ReShade. Also swaps upscalers.", "In game: Insert → enable Neural Rendering."]
                    };
                    let opti_note = if native {
                        ""
                    } else {
                        "Needs a game with its own DLSS — this one has none."
                    };
                    let aio_title = "ReShade + standalone AIO \u{00b7} experimental";
                    let aio_lines = [
                        "kibblerz's all-in-one: neural rendering, super resolution, frame generation.",
                        "In game: Home \u{2192} Add-ons \u{2192} Standalone DLSS-NR + SR. Windowed mode recommended.",
                    ];
                    let aio_note = if aio_ok {
                        ""
                    } else if ok_status.as_ref().is_some_and(|s| s.is32()) {
                        "64-bit games only."
                    } else {
                        "Needs a game ReShade can reach from dxgi.dll."
                    };
                    let aio_h = engine_card_height(ui, col_w, aio_title, &aio_lines, aio_note);
                    let mut card_h = engine_card_height(ui, col_w, reshade_title, &reshade_lines, reshade_note)
                        .max(engine_card_height(ui, col_w, opti_title, &opti_lines, opti_note));
                    if three_up {
                        card_h = card_h.max(aio_h);
                    }
                    let (row_rect, _) =
                        ui.allocate_exact_size(Vec2::new(row_w, card_h), egui::Sense::hover());
                    let left = egui::Rect::from_min_size(row_rect.min, Vec2::new(col_w, card_h));
                    let right = egui::Rect::from_min_size(
                        egui::pos2(row_rect.left() + col_w + gap, row_rect.top()),
                        Vec2::new(col_w, card_h),
                    );
                    if engine_card(
                        ui,
                        left,
                        self.engine == Engine::ReShade,
                        !amd,
                        reshade_title,
                        &reshade_lines,
                        reshade_note,
                    ) {
                        self.engine = Engine::ReShade;
                    }
                    if engine_card(
                        ui,
                        right,
                        self.engine == Engine::Opti,
                        native,
                        opti_title,
                        &opti_lines,
                        opti_note,
                    ) {
                        self.engine = Engine::Opti;
                    }
                    let row2 = if three_up {
                        egui::Rect::from_min_size(
                            egui::pos2(row_rect.left() + (col_w + gap) * 2.0, row_rect.top()),
                            Vec2::new(col_w, card_h),
                        )
                    } else {
                        // Half width like the two above it: a full-width third
                        // card was mostly empty (#77).
                        ui.add_space(gap);
                        let (r, _) = ui
                            .allocate_exact_size(Vec2::new(row_w, aio_h), egui::Sense::hover());
                        egui::Rect::from_min_size(r.min, Vec2::new(col_w, aio_h))
                    };
                    if engine_card(
                        ui,
                        row2,
                        self.engine == Engine::Aio,
                        aio_ok,
                        aio_title,
                        &aio_lines,
                        aio_note,
                    ) {
                        self.engine = Engine::Aio;
                    }
                }
                if self.engine == Engine::Opti && amd {
                    ui.add_space(14.0);
                    ui.label(
                        RichText::new(
                            "AMDNR carries its own network, so there is no NVIDIA model to fetch. Neural Rendering is on from the first start; it is heavy on a Radeon, so expect a large frame cost. Easy Anti-Cheat games need EOS_USE_ANTICHEATCLIENTNULL=1 as a Windows user variable first.",
                        )
                        .font(t::plex(11.0))
                        .color(t::TEXT_DIM),
                    );
                } else if self.engine == Engine::Opti {
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.label(
                            RichText::new("OPTISCALER BUILD")
                                .font(t::plex_semibold(11.0))
                                .color(t::TEXT_MUTED),
                        );
                        for (presr, label) in
                            [(false, "Stable"), (true, "Pre-SR multipass \u{00b7} experimental")]
                        {
                            let on = self.opti_presr == presr;
                            let btn = egui::Button::new(
                                RichText::new(label)
                                    .font(t::plex_medium(12.0))
                                    .color(if on { t::BG } else { t::TEXT_SOFT }),
                            )
                            .fill(if on { t::ACCENT } else { Color32::TRANSPARENT })
                            .stroke(Stroke::new(
                                1.0,
                                if on { t::ACCENT } else { t::BORDER_STRONG },
                            ))
                            .corner_radius(CornerRadius::same(8))
                            .min_size(Vec2::new(if presr { 200.0 } else { 90.0 }, 30.0));
                            if ui.add(btn).clicked() {
                                self.opti_presr = presr;
                            }
                        }
                    });
                    ui.label(
                        RichText::new(if self.opti_presr {
                            "wilsjo2's fork: the network runs BEFORE super resolution, on the \
                             smaller image, in 1-3 passes. Bigger download (about 160 MB) and \
                             barely tested here \u{2014} report what you see."
                        } else {
                            "Dagherbou's build: the network runs after super resolution. \
                             The one most people are running."
                        })
                        .font(t::plex(11.0))
                        .color(t::TEXT_DIM),
                    );
                    // RTX 40 only: the 50 series has multi-frame generation of
                    // its own, and the Ampere/Turing unlock in the same ini
                    // needs a DLL nobody publishes, so it is not offered (#83).
                    if self.opti_presr
                        && ok_status
                            .as_ref()
                            .and_then(|s| s.gpu.as_ref())
                            .is_some_and(|(_, t)| *t == crate::gpu::Tier::Rtx40)
                    {
                        ui.add_space(6.0);
                        let mut on = self.ada_mfg;
                        let cb = egui::Checkbox::new(
                            &mut on,
                            RichText::new(
                                "RTX 40 multi-frame generation \u{2014} built into this build, no extra files. The game must have frame generation of its own.",
                            )
                            .font(t::plex(11.5))
                            .color(t::TEXT_SOFT),
                        );
                        if ui
                            .add_enabled(!self.running && !self.rtxmfg_with, cb)
                            .changed()
                        {
                            self.ada_mfg = on;
                        }
                    }
                    // RTX 20/30: the unlock lives in ShyVortex's build only, so
                    // the tick swaps the build underneath rather than adding a
                    // fourth choice to learn (#65).
                    if ok_status
                        .as_ref()
                        .and_then(|s| s.gpu.as_ref())
                        .is_some_and(|(_, t)| *t == crate::gpu::Tier::Rtx2030)
                    {
                        ui.add_space(6.0);
                        let mut on = self.ampere_mfg;
                        let cb = egui::Checkbox::new(
                            &mut on,
                            RichText::new(
                                "Unlock multi-frame generation on this RTX 20/30 card (3X\u{2013}4X) \u{2014} the game must have DLSS frame generation of its own \u{00b7} experimental",
                            )
                            .font(t::plex(11.5))
                            .color(t::TEXT_SOFT),
                        );
                        if ui.add_enabled(!self.running, cb).changed() {
                            self.ampere_mfg = on;
                            // That build flickers below 100% model resolution.
                            if on {
                                self.working_scale = 1.0;
                            }
                        }
                        if self.ampere_mfg {
                            ui.label(
                                RichText::new(
                                    "Installs ShyVortex's OptiScaler build (wilsjo2's pre-SR fork plus sdli1995's Turing/Ampere unlock and the Streamline runtime) in place of the build above, plus its DLSS SR/RR add-on (about 112 MB to download; off until picked in the overlay). One report of it failing on Forza Horizon 6 on RTX 20.",
                                )
                                .font(t::plex(11.0))
                                .color(t::TEXT_DIM),
                            );
                        }
                    }
                    // OptiScaler's own frame generation, any RTX card. The FSR
                    // 3.1 libraries ship in the package already, so this is ini
                    // keys and nothing to fetch. D3D12 only: every FG output in
                    // that ini is a D3D12 component.
                    if ok_status
                        .as_ref()
                        .is_some_and(|s| matches!(s.api, game::Api::Dx12 | game::Api::Unknown))
                    {
                        ui.add_space(6.0);
                        let mut on = self.opti_fg;
                        let cb = egui::Checkbox::new(
                            &mut on,
                            RichText::new(
                                "Frame generation (2X, FSR 3.1 inside OptiScaler) \u{2014} any RTX card. Turn the game's own frame generation off; expect added latency.",
                            )
                            .font(t::plex(11.5))
                            .color(t::TEXT_SOFT),
                        );
                        if ui.add_enabled(!self.running, cb).changed() {
                            self.opti_fg = on;
                        }
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.label(
                            RichText::new("MODEL RESOLUTION")
                                .font(t::plex_semibold(11.0))
                                .color(t::TEXT_MUTED),
                        );
                        ui.label(
                            RichText::new(
                                "\u{2014} the frame stays full size; only the model's own work is done smaller",
                            )
                            .font(t::plex(11.0))
                            .color(t::TEXT_DIM),
                        );
                    });
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        // Cost falls with the square, so the saving is worth naming.
                        for (scale, label, note) in [
                            (1.0_f32, "100%", "full cost"),
                            (0.75, "75%", "about half the cost"),
                            (0.5, "50%", "about a quarter"),
                        ] {
                            let on = (self.working_scale - scale).abs() < 0.01;
                            let btn = egui::Button::new(
                                RichText::new(label)
                                    .font(t::plex_medium(12.0))
                                    .color(if on { t::BG } else { t::TEXT_SOFT }),
                            )
                            .fill(if on { t::ACCENT } else { Color32::TRANSPARENT })
                            .stroke(Stroke::new(1.0, if on { t::ACCENT } else { t::BORDER_STRONG }))
                            .corner_radius(CornerRadius::same(8))
                            .min_size(Vec2::new(72.0, 30.0));
                            if ui.add(btn).on_hover_text(note).clicked() {
                                self.working_scale = scale;
                            }
                        }
                        ui.label(
                            RichText::new(match self.working_scale {
                                s if s >= 0.99 => "The model runs at full output resolution.",
                                s if s >= 0.74 => "Costs about half as much; the biggest single fps lever here.",
                                _ => "Costs about a quarter; the model's contribution is softer.",
                            })
                            .font(t::plex(11.0))
                            .color(t::TEXT_DIM),
                        );
                    });
                    // wilsjo2's pre-SR fork, and ShyVortex's build made from it,
                    // hand the model colour at the working size but depth and
                    // motion at full size below 100%, so the picture flickers
                    // and keeps settling after the camera stops (DLSS5-Feeder
                    // 1.17.0-beta.2 notes; fixed in jlrouzies-fr's v0.8.92).
                    if self.working_scale < 0.99 && (self.opti_presr || self.ampere_mfg) {
                        ui.label(
                            RichText::new(
                                "This OptiScaler build flickers and keeps settling after the camera stops at any model resolution below 100% (a known bug in the pre-SR fork it is built on). Pick 100% if you see that.",
                            )
                            .font(t::plex(11.0))
                            .color(t::WARN),
                        );
                    }
                }
                if self.engine == Engine::ReShade {
                    ui.add_space(14.0);
                    if !native {
                        self.upstream_on = false;
                    }
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.label(
                            RichText::new("WHICH NEURAL ADD-ON")
                                .font(t::plex_semibold(11.0))
                                .color(t::TEXT_MUTED),
                        );
                        ui.label(
                            RichText::new(if native {
                                "\u{2014} all of them run DLSS 5; the DLSS 5 add-on is the default for a game with its own DLSS"
                            } else {
                                "\u{2014} only the DLSS 5 add-on works in a game with no DLSS of its own"
                            })
                            .font(t::plex(11.0))
                            .color(t::TEXT_DIM),
                        );
                    });
                    let gap = 8.0;
                    let row_w = ui.available_width();
                    let col_w = ((row_w - gap) / 2.0).floor();
                    // ShortFuse's add-on: the RenoDX author's own consumer, for
                    // 64-bit games with DLSS of their own.
                    let sf_ok = native && ok_status.as_ref().is_some_and(|s| !s.is32());
                    if !sf_ok && self.consumer == installer::Consumer::ShortFuse {
                        self.consumer = installer::Consumer::Dlss5;
                    }
                    let sf_title = "ShortFuse's DLSS add-on";
                    let sf_lines = [
                        "From the author of RenoDX. Hooks the game's own DLSS in DX11 and DX12, so no bridge.",
                        "In game: Home \u{2192} Add-ons \u{2192} RenoDX DLSS.",
                    ];
                    let sf_note = if sf_ok {
                        ""
                    } else {
                        "Needs a 64-bit game with its own DLSS."
                    };
                    let sf_h = engine_card_height(ui, col_w, sf_title, &sf_lines, sf_note);
                    let (sf_row, _) =
                        ui.allocate_exact_size(Vec2::new(row_w, sf_h), egui::Sense::hover());
                    if engine_card(
                        ui,
                        egui::Rect::from_min_size(sf_row.min, Vec2::new(col_w, sf_h)),
                        !self.upstream_on && self.consumer == installer::Consumer::ShortFuse,
                        sf_ok,
                        sf_title,
                        &sf_lines,
                        sf_note,
                    ) {
                        self.upstream_on = false;
                        self.consumer = installer::Consumer::ShortFuse;
                    }
                    ui.add_space(gap);
                    let stable_title = "Default \u{2014} RenoDX DLSS 5 add-on";
                    let stable_lines = [
                        "Newest build. On 8.x it runs before the game's upscale (Render hook point), set for you.",
                        "In game: Home \u{2192} Add-ons \u{2192} DLSS 5 Neural Rendering.",
                    ];
                    let up_title = "Experimental \u{2014} Neural Upstream";
                    let up_lines = [
                        "Runs the network before the upscaler, at render resolution, so it costs less.",
                        "Replaces the other add-ons. Read the warning below first.",
                    ];
                    let up_note = if native {
                        ""
                    } else {
                        "Needs a game with its own DLSS \u{2014} this one has none."
                    };
                    let card_h = engine_card_height(ui, col_w, stable_title, &stable_lines, "")
                        .max(engine_card_height(ui, col_w, up_title, &up_lines, up_note));
                    let (row_rect, _) =
                        ui.allocate_exact_size(Vec2::new(row_w, card_h), egui::Sense::hover());
                    let left = egui::Rect::from_min_size(row_rect.min, Vec2::new(col_w, card_h));
                    let right = egui::Rect::from_min_size(
                        egui::pos2(row_rect.left() + col_w + gap, row_rect.top()),
                        Vec2::new(col_w, card_h),
                    );
                    if engine_card(
                        ui,
                        left,
                        !self.upstream_on && self.consumer == installer::Consumer::Dlss5,
                        true,
                        stable_title,
                        &stable_lines,
                        "",
                    ) {
                        self.upstream_on = false;
                        self.consumer = installer::Consumer::Dlss5;
                    }
                    if engine_card(
                        ui,
                        right,
                        self.upstream_on,
                        native,
                        up_title,
                        &up_lines,
                        up_note,
                    ) {
                        self.upstream_on = true;
                    }
                    if self.upstream_on {
                        ui.add_space(6.0);
                        // The add-on reads these from ReShade.ini at startup, so
                        // the choice can be made here rather than only in the
                        // in-game overlay (#68).
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            ui.label(
                                RichText::new("HOW TRANSFORMATIVE")
                                    .font(t::plex_semibold(11.0))
                                    .color(t::TEXT_MUTED),
                            );
                            let current = reshade_ini::UPSTREAM_PRESETS
                                .iter()
                                .find(|(_, id, _)| *id == self.upstream_preset)
                                .map(|(n, ..)| *n)
                                .unwrap_or("Reference");
                            egui::ComboBox::from_id_salt("upstream_preset")
                                .selected_text(RichText::new(current).font(t::plex(12.0)))
                                .width(150.0)
                                .show_ui(ui, |ui| {
                                    for (name, id, _) in reshade_ini::UPSTREAM_PRESETS {
                                        ui.selectable_value(
                                            &mut self.upstream_preset,
                                            id,
                                            RichText::new(name).font(t::plex(12.0)),
                                        );
                                    }
                                });
                            ui.label(
                                RichText::new(match self.upstream_preset {
                                    1 => "Keeps the lighting work, holds back invented detail.",
                                    2 => "Half way: detail is enhanced but not rebuilt.",
                                    4 => "Past what the network intends \u{2014} detail starts looking drawn.",
                                    5 => "Deliberately overcooked: waxy skin, invented surfaces.",
                                    _ => "Everything the network wants to do. Its own default.",
                                })
                                .font(t::plex(11.0))
                                .color(t::TEXT_DIM),
                            );
                        });
                        ui.add_space(6.0);
                        let warn = "EXPERIMENTAL. Using DLSS Frame Generation? Set this add-on to \
                                    Quality in the ReShade overlay, so the network runs on every \
                                    frame. At any lower setting it runs on one frame in two or \
                                    three, the rendered frame interval alternates, and frame \
                                    generation cannot pace through the swing: stutter and flashes \
                                    that get worse the higher the multiplier. Its author tested it \
                                    against GTA V Enhanced and Bright Memory: Infinite only.";
                        Frame::new()
                            .fill(Color32::from_rgb(0x2a, 0x22, 0x18))
                            .stroke(Stroke::new(1.0, Color32::from_rgb(0x7a, 0x5a, 0x22)))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin {
                                left: 12,
                                right: 12,
                                top: 9,
                                bottom: 9,
                            })
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(warn)
                                        .font(t::plex(11.0))
                                        .color(Color32::from_rgb(0xe8, 0xc9, 0x8a)),
                                );
                            });
                    }
                }
                ui.add_space(6.0);
                ui.add_space(6.0);
                }
                // The engine card's own border ended flush against this
                // heading, which read as the two touching (#77).
                ui.add_space(12.0);

                // ── component list (status, not controls) ────────
                ui.label(
                    RichText::new("WHAT IS IN THE GAME FOLDER")
                        .font(t::plex_semibold(11.0))
                        .color(t::TEXT_MUTED),
                );
                let gap = 24.0;
                let tile_h = 44.0;
                let row_w = ui.available_width();
                let col_w = ((row_w - gap) / 2.0).floor();
                // Which consumer the tile list shows: the picked one when
                // Advanced is closed, the chosen card when it is open.
                let sf_on = if self.advanced {
                    self.consumer == installer::Consumer::ShortFuse
                } else {
                    ok_status
                        .as_ref()
                        .and_then(setup::current)
                        .is_some_and(|p| p.engine == Engine::ReShade && p.consumer == installer::Consumer::ShortFuse)
                };
                let tiles = tiles_for(
                    ok_status.as_ref(),
                    self.engine,
                    self.renodx_on,
                    self.upstream_on && self.advanced,
                    sf_on,
                );
                for row in tiles.chunks(2) {
                    let (row_rect, _) =
                        ui.allocate_exact_size(Vec2::new(row_w, tile_h), egui::Sense::hover());
                    for (i, tl) in row.iter().enumerate() {
                        let x = row_rect.left() + i as f32 * (col_w + gap);
                        let rect = egui::Rect::from_min_size(
                            egui::pos2(x, row_rect.top()),
                            Vec2::new(col_w, tile_h),
                        );
                        tile(ui, rect, tl, ok_status.as_ref());
                    }
                }

                // ── RenoDX HDR mod ────────────────────────────────
                if let Some(s) = &ok_status {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.label(
                            RichText::new("RENODX HDR MOD")
                                .font(t::plex_semibold(11.0))
                                .color(t::TEXT_MUTED),
                        );
                        let dim = |ui: &mut egui::Ui, text: String| {
                            ui.label(RichText::new(text).font(t::plex(11.0)).color(t::TEXT_DIM));
                        };
                        if let Some(installed) = &s.renodx_mod {
                            dim(ui, format!("— installed: {installed} (Remove takes it out too)"));
                        } else if !s.foreign_renodx.is_empty() {
                            dim(ui, format!(
                                "— already present, not installed by this tool: {} (left untouched; ReShade loads one RenoDX mod per game)",
                                s.foreign_renodx.join(", ")
                            ));
                        } else {
                            match &self.renodx {
                                RenodxLookup::Idle | RenodxLookup::Pending => dim(ui, "— looking up clshortfuse/renodx for this game…".into()),
                                RenodxLookup::NotFound => dim(ui, "— no RenoDX mod is published for this game.".into()),
                                RenodxLookup::Failed(e) => dim(ui, format!("— lookup failed: {e}")),
                                RenodxLookup::Found(m) => {
                                    let label = format!("Also install {} — {} — from {}", m.file, m.status_label(), m.source_label());
                                    let cb = egui::Checkbox::new(&mut self.renodx_on, RichText::new(label).font(t::plex(12.0)).color(t::TEXT_SOFT));
                                    ui.add_enabled(!self.running, cb).on_hover_text(
                                        "Game-specific HDR / tone-mapping mod from the RenoDX project. Loads beside the DLSS 5 add-on (different add-on name, different settings section). Turn Windows AutoHDR / RTX HDR off to avoid double tone mapping.",
                                    );
                                    if self.engine == Engine::Opti {
                                        dim(ui, "— ReShade goes in as ReShade64.dll, loaded by OptiScaler (LoadReshade=true)".into());
                                    }
                                    if !m.note.is_empty() {
                                        dim(ui, format!("— {}", m.note));
                                    }
                                }
                            }
                        }
                    });
                }

                // ── actions ───────────────────────────────────────
                let can_run = ok_status.is_some() && problems.is_empty() && !self.running;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let install = egui::Button::new(RichText::new("Install DLSS 5").font(t::plex_semibold(14.0)).color(t::BG))
                        .fill(t::ACCENT)
                        .stroke(Stroke::NONE)
                        .corner_radius(CornerRadius::same(8))
                        .min_size(Vec2::new(180.0, 42.0));
                    if ui.add_enabled(can_run, install).clicked() {
                        self.start(None);
                    }
                    let remove = egui::Button::new(RichText::new("Remove").font(t::plex_medium(13.0)).color(t::TEXT_OFF))
                        .fill(Color32::TRANSPARENT)
                        .stroke(Stroke::new(1.0, t::BORDER_STRONG))
                        .corner_radius(CornerRadius::same(8))
                        .min_size(Vec2::new(90.0, 42.0));
                    if ui.add_enabled(ok_status.is_some() && !self.running, remove).clicked() {
                        self.confirm_remove = true;
                    }
                    let diag = egui::Button::new(
                        RichText::new("Diagnose").font(t::plex_medium(13.0)).color(t::TEXT_OFF),
                    )
                    .fill(Color32::TRANSPARENT)
                    .stroke(Stroke::new(1.0, t::BORDER_STRONG))
                    .corner_radius(CornerRadius::same(8))
                    .min_size(Vec2::new(96.0, 42.0));
                    if ui
                        .add_enabled(ok_status.is_some() && !self.running, diag)
                        .on_hover_text(
                            "Reads this game's ReShade and feed logs and says why neural rendering is or is not running. Play the game first.",
                        )
                        .clicked()
                    {
                        self.run_diagnose();
                    }
                    let report = egui::Button::new(
                        RichText::new("Save report").font(t::plex_medium(13.0)).color(t::TEXT_OFF),
                    )
                    .fill(Color32::TRANSPARENT)
                    .stroke(Stroke::new(1.0, t::BORDER_STRONG))
                    .corner_radius(CornerRadius::same(8))
                    .min_size(Vec2::new(110.0, 42.0));
                    if ui
                        .add_enabled(ok_status.is_some() && !self.running, report)
                        .on_hover_text(
                            "Writes one zip to your Desktop with this game's logs, inis, folder listing and Diagnose output — attach it to a GitHub issue.",
                        )
                        .clicked()
                    {
                        self.save_report();
                    }
                    let vulkan = ok_status
                        .as_ref()
                        .is_some_and(|s| s.api == game::Api::Vulkan);
                    if vulkan {
                        let vk_btn = egui::Button::new(
                            RichText::new("Copy Vulkan Feeder kit")
                                .font(t::plex_medium(13.0))
                                .color(t::TEXT_OFF),
                        )
                        .fill(Color32::TRANSPARENT)
                        .stroke(Stroke::new(1.0, t::BORDER_STRONG))
                        .corner_radius(CornerRadius::same(8))
                        .min_size(Vec2::new(170.0, 42.0));
                        if ui
                            .add_enabled(!self.running, vk_btn)
                            .on_hover_text(
                                "Copies dlss5-feed.addon64 + DLSS5_Feed.fx + VULKAN-SETUP.txt. \
                                 Does not register a Vulkan layer — finish with ReShade Setup.",
                            )
                            .clicked()
                        {
                            if let Some(exe) = self.exe() {
                                let dir = exe.parent().unwrap().to_path_buf();
                                match installer::copy_vulkan_feeder_kit(&dir) {
                                    Ok(files) => {
                                        self.log.push(LogLine::Ok(format!(
                                            "Vulkan kit: {}",
                                            files.join(", ")
                                        )));
                                        self.inspect_resolved();
                                    }
                                    Err(e) => {
                                        self.log.push(LogLine::Fail(format!("{e:#}")));
                                        self.last_error = Some(format!("{e:#}"));
                                    }
                                }
                            }
                        }
                    }
                });
                // The status line used to sit in a right-to-left layout on the
                // button row. "Incomplete: missing <every file>" does not wrap
                // there: it ran leftwards straight over Install, Remove and
                // Diagnose, took the clicks, and pushed a horizontal scrollbar
                // onto the page (#77). Its own row, wrapped, cannot do that.
                {
                    let missing = ok_status
                        .as_ref()
                        .map(installer::missing_install_files)
                        .unwrap_or_default();
                        let stale = self
                            .exe()
                            .and_then(|e| {
                                self.meta
                                    .values()
                                    .find(|m| m.exe == e)
                                    .map(|m| m.stale.clone())
                            })
                            .unwrap_or_default();
                        let msg = if self.running || !self.progress_msg.is_empty() {
                            self.progress_msg.clone()
                        } else if !missing.is_empty() {
                            format!("Incomplete: missing {}", missing.join(", "))
                        } else if !stale.is_empty() {
                            format!("Update available: {}", stale.join("; "))
                        } else if complete {
                            "Everything is in place.".to_owned()
                        } else {
                            String::new()
                        };
                        let color = if msg.starts_with("Failed")
                            || msg.starts_with("Incomplete")
                        {
                            t::DANGER
                        } else if msg.starts_with("Update available") {
                            t::WARN
                        } else {
                            t::ACCENT
                        };
                    if !msg.is_empty() {
                        ui.add_space(6.0);
                        ui.add(
                            egui::Label::new(
                                RichText::new(msg).font(t::plex_medium(12.0)).color(color),
                            )
                            .wrap(),
                        );
                    }
                }

                // Offline knobs / expected FPS from Feeder perf log. Only for a
                // game on the Feeder route: a game with its own DLSS has no
                // Feeder and nothing to tune here (#77).
                if ok_status
                    .as_ref()
                    .is_some_and(|s| s.mode == game::Mode::Feeder)
                    && self.engine == Engine::ReShade
                {
                    self.knobs_panel(ui);
                }

                // ── progress ──────────────────────────────────────
                let (bar, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 4.0), egui::Sense::hover());
                ui.painter().rect_filled(bar, CornerRadius::same(2), t::BORDER);
                let frac = if self.running { self.progress as f32 / 100.0 } else if self.progress == 100 || complete { 1.0 } else { 0.0 };
                if frac > 0.0 {
                    let mut fill = bar;
                    fill.set_width(bar.width() * frac);
                    ui.painter().rect_filled(fill, CornerRadius::same(2), t::ACCENT);
                }

                // ── log ───────────────────────────────────────────
                let hint_h = 34.0;
                let fails: Vec<&LogLine> = self
                    .log
                    .iter()
                    .filter(|l| matches!(l, LogLine::Fail(_)))
                    .collect();
                let oks = self
                    .log
                    .iter()
                    .filter(|l| matches!(l, LogLine::Ok(_) | LogLine::Step(_)))
                    .count();
                let summary = if self.log.is_empty() {
                    "Install log — empty".to_owned()
                } else if !fails.is_empty() {
                    format!(
                        "Install log — {} error(s), {} step(s)",
                        fails.len(),
                        oks
                    )
                } else {
                    format!("Install log — {} line(s)", self.log.len())
                };
                ui.horizontal(|ui| {
                    let arrow = if self.log_expanded { "▾" } else { "▸" };
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(format!("{arrow} {summary}"))
                                    .font(t::plex_medium(12.0))
                                    .color(if fails.is_empty() {
                                        t::TEXT_MUTED
                                    } else {
                                        t::DANGER
                                    }),
                            )
                            .fill(Color32::TRANSPARENT)
                            .stroke(Stroke::NONE),
                        )
                        .clicked()
                    {
                        self.log_expanded = !self.log_expanded;
                    }
                });
                if self.log_expanded {
                    let log_h = (ui.available_height() - hint_h - 12.0).max(80.0);
                    Frame::new()
                        .fill(t::BG)
                        .stroke(Stroke::new(1.0, t::BORDER))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(12, 10))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.set_height(log_h - 20.0);
                            egui::ScrollArea::vertical().stick_to_bottom(fails.is_empty()).show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.set_width(ui.available_width());
                                // Failures first so they are not buried under ok lines.
                                let mut ordered: Vec<&LogLine> = Vec::with_capacity(self.log.len());
                                ordered.extend(self.log.iter().filter(|l| matches!(l, LogLine::Fail(_))));
                                ordered.extend(self.log.iter().filter(|l| !matches!(l, LogLine::Fail(_))));
                                for l in ordered {
                                    match l {
                                        LogLine::Step(s) => {
                                            let (idx, rest) = s.split_once(' ').unwrap_or(("", s));
                                            ui.horizontal(|ui| {
                                                ui.spacing_mut().item_spacing.x = 6.0;
                                                ui.label(RichText::new(idx).font(t::mono(11.5)).color(t::TEXT_DIM));
                                                ui.label(RichText::new(rest).font(t::mono(11.5)).color(t::TEXT_MUTED));
                                            });
                                        }
                                        LogLine::Ok(s) => { ui.label(RichText::new(format!("      {s}")).font(t::mono(11.5)).color(t::ACCENT)); }
                                        LogLine::Fail(s) => { ui.label(RichText::new(format!("      {s}")).font(t::mono(11.5)).color(t::DANGER)); }
                                        LogLine::Plain(s) => { ui.label(RichText::new(s).font(t::mono(11.5)).color(t::TEXT)); }
                                    }
                                }
                            });
                        });
                } else if !fails.is_empty() {
                    ui.label(
                        RichText::new(fails.iter().filter_map(|l| match l {
                            LogLine::Fail(s) => Some(s.as_str()),
                            _ => None,
                        }).take(2).collect::<Vec<_>>().join(" · "))
                        .font(t::mono(11.0))
                        .color(t::DANGER),
                    );
                }

                ui.label(RichText::new(
                    "After install, in game: press Home for the ReShade overlay, open the DLSS 5 Neural Rendering panel and enable it. \
                     Keep MSAA/SSAA off. Check dlss5-feed.log next to the exe for 'feature ready'. \
                     Optional TRAA (LUMENITE: TRAA): keep it BELOW DLSS 5 Feed; Edge Detection=Geometric + Protect UI/text on — \
                     re-run install to patch TRAA if UI still smears.")
                    .font(t::plex(11.0)).color(t::TEXT_DIM));
                    });
            });

        // ── dialogs ───────────────────────────────────────────────
        if self.confirm_remove {
            egui::Window::new(RichText::new("Remove DLSS 5 files").font(t::sora(14.0)))
                .collapsible(false).resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ui.ctx(), |ui| {
                    ui.label("Remove the DLSS 5 files from this game?

Remove takes out what this tool added; ReShade stays.
Remove incl. ReShade also deletes ReShade (dxgi.dll, ini/logs). Leftover shaders in reshade-shaders are kept; refused only if a foreign .addon64/.addon32 is still there. Never touches dgVoodoo d3d9.dll.");
                    ui.horizontal(|ui| {
                        if ui.button("Remove").clicked() { self.confirm_remove = false; self.start(Some(false)); }
                        if ui.button("Remove incl. ReShade").clicked() { self.confirm_remove = false; self.start(Some(true)); }
                        if ui.button("Cancel").clicked() { self.confirm_remove = false; }
                    });
                });
        }
        if let Some(err) = self.last_error.clone() {
            egui::Window::new(RichText::new("DLSS5oneclick").font(t::sora(14.0)))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ui.ctx(), |ui| {
                    ui.set_max_width(480.0);
                    ui.label(RichText::new(&err).color(t::DANGER));
                    if ui.button("OK").clicked() {
                        self.last_error = None;
                    }
                });
        }
    }
}

pub fn run() -> eframe::Result {
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([1100.0, 780.0])
        // A 1366x768 screen has ~730 px of usable height once the taskbar and the
        // title bar are gone, so a 620 px floor left the window unshrinkable there
        // and the buttons unreachable (#64). Everything scrolls now, so this can go
        // as small as the layout itself needs.
        .with_min_inner_size([640.0, 420.0])
        .with_title(concat!("DLSS5oneclick ", env!("CARGO_PKG_VERSION")));
    if let Some(icon) = logo::icon_data() {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        concat!("DLSS5oneclick ", env!("CARGO_PKG_VERSION")),
        options,
        Box::new(|cc| Ok(Box::new(App::new(cc)))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::{stub_status, Api, Mode};

    /// A long game title used to wrap and then get sliced by the caption's
    /// clip rect, so it read as cut off mid-word. Shorten it honestly (#77).
    #[test]
    fn a_long_title_is_shortened_with_an_ellipsis() {
        // Fake metrics: every character is 10 wide.
        let measure = |t: &str| t.chars().count() as f32 * 10.0;

        assert_eq!(truncate_to_fit("Spore", 100.0, measure), "Spore");

        let long = "The Witcher 3: Wild Hunt - Game of the Year Edition";
        let out = truncate_to_fit(long, 100.0, measure);
        assert!(out.ends_with('\u{2026}'), "{out}");
        assert!(measure(&out) <= 100.0, "{out}");
        assert!(long.starts_with(out.trim_end_matches('\u{2026}')), "{out}");

        // Multi-byte titles must not be cut through a character.
        let jp = "ファイナルファンタジー";
        let out = truncate_to_fit(jp, 45.0, measure);
        assert!(measure(&out) <= 45.0, "{out}");
        assert!(jp.starts_with(out.trim_end_matches('\u{2026}')), "{out}");
    }

    /// A finished OptiScaler install must not show a missing row: OptiScaler
    /// carries its own neural pass, so `renodx-dlss5.addon64` is never
    /// installed on that route and asking for it contradicted `complete()` (#66).
    #[test]
    fn opti_route_tiles_agree_with_complete() {
        let mut st = stub_status(Mode::Native, Api::Dx11);
        st.opti = true;
        st.dlssnr = true;
        assert!(st.complete());
        let tiles = tiles_for(Some(&st), Engine::Opti, false, false, false);
        let missing: Vec<&str> = tiles
            .iter()
            .filter(|t| !(t.ok)(&st) && !t.optional)
            .map(|t| t.title)
            .collect();
        assert!(missing.is_empty(), "shown as missing: {missing:?}");
    }

    /// The ReShade route still wants both files, and still says so when the
    /// add-on is absent.
    #[test]
    fn reshade_route_still_wants_the_addon() {
        let mut st = stub_status(Mode::Native, Api::Dx11);
        st.reshade = true;
        st.dlssnr = true;
        let tiles = tiles_for(Some(&st), Engine::ReShade, false, false, false);
        assert!(tiles
            .iter()
            .any(|t| t.title == "DLSS 5 add-on \u{00b7} leaked" && !(t.ok)(&st)));
    }

    /// At the default 1100 px window (478 px cards) the AIO card's lines wrap, and the card
    /// grows to hold them instead of letting them run past its border (#94).
    #[test]
    fn engine_cards_grow_with_wrapped_text() {
        let ctx = egui::Context::default();
        t::install(&ctx);
        let mut heights = (0.0f32, 0.0f32, 0.0f32);
        ctx.begin_pass(egui::RawInput::default());
        {
            let mut root = egui::Ui::new(ctx.clone(), egui::Id::new("t"), egui::UiBuilder::new());
            egui::CentralPanel::default().show(&mut root, |ui| {
                let lines = [
                    "kibblerz's all-in-one: neural rendering, super resolution, frame generation.",
                    "In game: Home \u{2192} Add-ons \u{2192} Standalone DLSS-NR + SR. Windowed mode recommended.",
                ];
                let short = ["The default. Works in every supported game.", "In game: Home → Add-ons → DLSS 5 Neural Rendering."];
                heights.0 = engine_card_height(ui, 478.0, "ReShade + standalone AIO · experimental", &lines, "");
                heights.1 = engine_card_height(ui, 478.0, "ReShade + DLSS 5 add-on", &short, "");
                heights.2 = engine_card_height(ui, 1000.0, "ReShade + standalone AIO · experimental", &lines, "");
            });
        }
        ctx.end_pass().textures_delta.clear();
        // Two wrapped lines: two more 11 px rows than the unwrapped card.
        assert!(
            heights.0 >= heights.2 + 2.0 * 11.0,
            "{} vs {}",
            heights.0,
            heights.2
        );
        // Short lines at the same width still fit the base height.
        assert_eq!(heights.1, 74.0);
        // Nothing wraps at 1000 px.
        assert_eq!(heights.2, 74.0);
    }

    fn game_at(dir: &str) -> library::Game {
        library::Game {
            title: dir.to_owned(),
            store: Store::Steam,
            dir: PathBuf::from(dir),
            exe_hint: None,
            installed: std::time::SystemTime::UNIX_EPOCH,
            poster: library::Poster::SteamCdn(0),
        }
    }

    /// An install started from the Setup page refreshes the card of the game it
    /// was for, found from the exe: deep exes, the deepest folder, and no
    /// prefix-of-a-name false matches.
    /// The saved library state survives a write and a read, so the installed
    /// cards can be drawn before the first inspection finishes.
    /// The card's "!" for missing shaders is for the Feeder's ReShade only: a
    /// game with its own DLSS, or RTXMFG / OptiScaler as dxgi.dll, has none to miss.
    #[test]
    fn missing_shaders_only_warn_where_the_feeder_needs_them() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path();
        std::fs::write(d.join(game::RESHADE_PROXY), b"x").unwrap();
        std::fs::write(d.join(game::RESHADE_MARKER), b"6.8.0").unwrap();
        let mut st = game::stub_status(game::Mode::Feeder, game::Api::Dx12);
        st.exe = d.join("game.exe");
        st.reshade = true;
        let latest = installer::Latest::default();
        assert!(meta_from_status(&st, &latest).shaders_missing);
        st.mode = game::Mode::Native;
        assert!(!meta_from_status(&st, &latest).shaders_missing);
        st.mode = game::Mode::Feeder;
        st.mfg_only = true;
        assert!(!meta_from_status(&st, &latest).shaders_missing);
        st.mfg_only = false;
        st.reshade = false;
        assert!(!meta_from_status(&st, &latest).shaders_missing);
    }

    #[test]
    fn a_game_state_round_trips_through_the_library_cache() {
        let m = GameMeta {
            api: "DirectX 12".into(),
            has_dlss: true,
            engine_path: "Native".into(),
            addon: true,
            ready: true,
            installed: true,
            stale: vec!["MFG add-on".into()],
            rt_likely: false,
            unreal_likely: true,
            unity_likely: false,
            re_engine: false,
            shaders_missing: false,
            wrong_folder: None,
            exe: PathBuf::from(r"C:\Games\A\game.exe"),
        };
        let mut cache = HashMap::new();
        cache.insert(cache_key(Path::new(r"C:\Games\A")), m);
        let text = serde_json::to_string(&cache).unwrap();
        let back: HashMap<String, GameMeta> = serde_json::from_str(&text).unwrap();
        let got = &back[r"c:\games\a"];
        assert!(got.installed && got.has_dlss && got.unreal_likely);
        assert_eq!(got.api, "DirectX 12");
        assert_eq!(got.stale, ["MFG add-on"]);
    }

    #[test]
    fn the_card_for_an_exe_is_found_by_its_folder() {
        let games = [
            game_at(r"D:\SteamLibrary\steamapps\common\Game"),
            game_at(r"D:\SteamLibrary\steamapps\common\Game Two"),
            game_at(r"D:\SteamLibrary\steamapps\common\Game\Sub"),
        ];
        let at = |p: &str| card_for_exe(Path::new(p), &games);
        assert_eq!(
            at(r"d:\steamlibrary\steamapps\common\game\bin\win64\g.exe"),
            Some(0)
        );
        assert_eq!(
            at(r"D:\SteamLibrary\steamapps\common\Game Two\g.exe"),
            Some(1)
        );
        assert_eq!(
            at(r"D:\SteamLibrary\steamapps\common\Game\Sub\x.exe"),
            Some(2)
        );
        assert_eq!(at(r"D:\SteamLibrary\steamapps\common\Gamer\g.exe"), None);
        assert_eq!(at(r"E:\elsewhere\g.exe"), None);
    }
}
