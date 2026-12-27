//! 总控：听写状态机（idle / arming / recording / finishing）、引擎切换、事件分发
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use crate::autostart;
use crate::cleanup;
use crate::common;
use crate::config::{self, Config};
use crate::dict::{self, Dict};
use crate::history::History;
use crate::hook::{self, HookHandle};
use crate::inject;
use crate::session::{self, MicEvent, Session, SessionParams};
use crate::sv::Recognizer;
use crate::ui::{menu_command, Overlay, Tray};
use crate::win::*;
use crate::wpack::{self, WpShared, ST_LOADING, ST_NOT_LOADED, ST_READY};

pub enum Event {
    Hotkey,
    HotkeyAlt,
    Armed(u64),
    Partial(u64, String),
    Final(u64, String),
    Error(u64, String),
    InjectError(String),
    Done(u64),
    SetEngine(String),
    SetMethod(String),
    Quit,
    SvLoadDone,
    WpReady,
}

/// 带“立即唤醒主线程”能力的事件发送器：后台线程发完事件后 PostMessage 通知主窗口，
/// 主线程在 ctl_wndproc 的 WM_APP_WAKE 分支立刻 poll，不必等 25ms 定时器。
#[derive(Clone)]
pub struct EventTx {
    tx: Sender<Event>,
    hwnd: usize,
}

impl EventTx {
    pub fn new(tx: Sender<Event>, hwnd: HWND) -> EventTx {
        EventTx { tx, hwnd: hwnd as usize }
    }

    pub fn send(&self, ev: Event) {
        if self.tx.send(ev).is_ok() && self.hwnd != 0 {
            unsafe {
                PostMessageW(self.hwnd as HWND, WM_APP_WAKE, 0, 0);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Idle,
    Arming,
    Recording,
    Finishing,
}

#[derive(Clone, Copy, PartialEq)]
enum EngineKind {
    SenseVoice,
    Parakeet,
    Windows,
}

fn engine_display_of(k: EngineKind) -> &'static str {
    match k {
        EngineKind::SenseVoice => "SenseVoice 中文",
        EngineKind::Parakeet => "Parakeet 英文",
        EngineKind::Windows => "Windows 语音包",
    }
}

fn engine_name_of(k: EngineKind) -> &'static str {
    match k {
        EngineKind::SenseVoice => "sensevoice",
        EngineKind::Parakeet => "parakeet",
        EngineKind::Windows => "windows",
    }
}

fn engine_kind_of(name: &str) -> EngineKind {
    match name {
        "windows" => EngineKind::Windows,
        "parakeet" => EngineKind::Parakeet,
        _ => EngineKind::SenseVoice,
    }
}

struct InjectCfg {
    method: String,
    restore: bool,
    press_enter: bool,
}

pub struct SvShared {
    pub loading: AtomicBool,
    pub ready: AtomicBool,
    pub error: Mutex<Option<String>>,
    pub rec: Mutex<Option<Arc<Recognizer>>>,
    /// 每次发起加载自增；切换引擎时自增以作废尚未完成的旧加载
    pub gen: AtomicU64,
}

fn mlock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct App {
    pub cfg: Config,
    pub overlay: Box<Overlay>,
    pub tray: Tray,
    state: State,
    sid: u64,
    cur_sid: u64,
    session_text: String,
    pending_engine: Option<String>,
    hide_at: Option<Instant>,
    engine: EngineKind,
    sv: Arc<SvShared>,
    wp: Arc<WpShared>,
    session: Option<Session>,
    inject_tx: Sender<Option<String>>,
    inject_cfg: Arc<Mutex<InjectCfg>>,
    tx: EventTx,
    rx: Receiver<Event>,
    level: Arc<AtomicI32>,
    hook: Option<HookHandle>,
    hwnd: HWND,
    quitting: bool,
    /// 当前 UI 轮询定时器间隔（ms）：听写中 25ms 保证电平条顺滑，空闲 100ms 降低唤醒与耗电
    timer_ms: u32,
    dict: Dict,
    history: History,
    /// 本次会话用于开始/结束提示的快捷键（主热键或英文热键）
    session_hotkey: String,
    /// 本次会话是否由英文快捷键触发（临时使用 Parakeet 英文引擎）
    session_alt: bool,
    /// 最近一次活跃（会话结束/加载完成）时间，用于低内存模式的空闲计时
    last_active: Instant,
    /// 录音中麦克风是否处于断开重连状态
    mic_lost: bool,
}

fn tray_hotkey_text(cfg: &Config) -> String {
    let main = common::pretty_hotkey(&cfg.hotkey);
    let alt = cfg.alt_hotkey.trim();
    if alt.is_empty() {
        main
    } else {
        format!("{} / {}", main, common::pretty_hotkey(alt))
    }
}

fn spawn_injector(rx: Receiver<Option<String>>, icfg: Arc<Mutex<InjectCfg>>, tx: EventTx) {
    thread::spawn(move || {
        let mut state = inject::PasteState::new();
        loop {
            // 到期且没有新文本时立即恢复旧剪贴板；有新文本则先处理新文本，不空等
            state.restore_if_due();
            let msg = match state.next_due() {
                Some(due) => {
                    let now = Instant::now();
                    let wait = due.saturating_duration_since(now).min(Duration::from_millis(1000));
                    match rx.recv_timeout(wait) {
                        Ok(m) => Some(m),
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
                None => match rx.recv() {
                    Ok(m) => Some(m),
                    Err(_) => break,
                },
            };
            let Some(Some(text)) = msg else { break };
            let (method, restore, enter) = {
                let c = mlock(&icfg);
                (c.method.clone(), c.restore, c.press_enter)
            };
            let res: Result<(), String> = if method == "type" {
                match inject::type_text(&text) {
                    Ok(()) => Ok(()),
                    Err(e) => {
                        // 模拟打字被 UIPI 拦截时兜底写入剪贴板，至少能让用户 Ctrl+V 手动粘贴
                        if inject::set_clipboard_text(&text).is_ok() {
                            Err("模拟打字被拦截（目标可能是管理员窗口），文字已复制到剪贴板，请按 Ctrl+V 粘贴".into())
                        } else {
                            Err(format!("{}；且无法写入剪贴板", e))
                        }
                    }
                }
            } else {
                state.paste(&text, restore, enter)
            };
            if let Err(e) = res {
                common::log(format!("[inject] failed: {}", e));
                let _ = tx.send(Event::InjectError(e));
            }
        }
    });
}

fn spawn_local_load(mut cfg: Config, engine_name: &'static str, sv: Arc<SvShared>, tx: EventTx, gen: u64) {
    // cfg.engine 保存的是用户选的主引擎；临时英文快捷键切到 Parakeet 时这里用传入的实际引擎覆盖，
    // 否则会错把主引擎模型加载进缓存、再用 Parakeet 会话去跑它
    cfg.engine = engine_name.to_string();
    thread::spawn(move || {
        // 模型加载是启动耗时大头：略提优先级，开机自启与其他启动项抢 CPU 时也能更快就绪
        unsafe {
            SetThreadPriority(GetCurrentThread(), 1 /* THREAD_PRIORITY_ABOVE_NORMAL */);
        }
        let t0 = Instant::now();
        let tag = if cfg.engine == "parakeet" { "parakeet" } else { "sensevoice" };
        match Recognizer::load(&cfg) {
            Ok((rec, _path)) => {
                if sv.gen.load(Ordering::SeqCst) == gen {
                    *mlock(&sv.rec) = Some(Arc::new(rec));
                    *mlock(&sv.error) = None;
                    sv.ready.store(true, Ordering::SeqCst);
                    common::log(format!("[{}] ready in {:.1}s", tag, t0.elapsed().as_secs_f64()));
                }
            }
            Err(e) => {
                if sv.gen.load(Ordering::SeqCst) == gen {
                    common::log(format!("[{}] load failed: {}", tag, e));
                    *mlock(&sv.error) = Some(e);
                }
            }
        }
        if sv.gen.load(Ordering::SeqCst) == gen {
            sv.loading.store(false, Ordering::SeqCst);
        }
        let _ = tx.send(Event::SvLoadDone);
    });
}

impl App {
    pub fn new(cfg: Config, hinst: HINSTANCE, hwnd: HWND) -> Result<Box<App>, String> {
        let (tx_raw, rx) = std::sync::mpsc::channel::<Event>();
        let tx = EventTx::new(tx_raw, hwnd);
        let (itx, irx) = std::sync::mpsc::channel::<Option<String>>();
        let inject_cfg = Arc::new(Mutex::new(InjectCfg {
            method: cfg.output_method.clone(),
            restore: cfg.restore_clipboard,
            press_enter: cfg.press_enter,
        }));
        spawn_injector(irx, inject_cfg.clone(), tx.clone());

        let sv = Arc::new(SvShared {
            loading: AtomicBool::new(false),
            ready: AtomicBool::new(false),
            error: Mutex::new(None),
            rec: Mutex::new(None),
            gen: AtomicU64::new(0),
        });
        let wp = WpShared::new(tx.clone());
        let engine = engine_kind_of(&cfg.engine);
        // 先启动模型加载线程，再初始化浮窗/托盘/热键：模型加载与界面初始化并行，缩短启动等待
        match engine {
            EngineKind::SenseVoice | EngineKind::Parakeet => {
                sv.loading.store(true, Ordering::SeqCst);
                let gen = sv.gen.fetch_add(1, Ordering::SeqCst) + 1;
                spawn_local_load(cfg.clone(), engine_name_of(engine), sv.clone(), tx.clone(), gen);
            }
            EngineKind::Windows => wpack::preload(&wp, cfg.culture.clone()),
        }

        let saved_overlay_pos = match (cfg.overlay_x, cfg.overlay_y) {
            (Some(x), Some(y)) => Some((x, y)),
            _ => None,
        };
        let overlay = Overlay::create(hinst, saved_overlay_pos, hwnd)?;
        // 托盘图标直接读 exe 内嵌资源，不再释放临时 ico 文件
        let hk_text = tray_hotkey_text(&cfg);
        let mut tray = Tray::new(hinst, hwnd, &hk_text);
        let tray_ok = tray.add();
        let hook = match hook::start(&cfg.hotkey, &cfg.alt_hotkey, hwnd) {
            Ok(h) => {
                common::log(format!("[app] hotkeys hooked: main={} alt={}", cfg.hotkey, if cfg.alt_hotkey.is_empty() { "(off)" } else { &cfg.alt_hotkey }));
                Some(h)
            }
            Err(e) => {
                common::log(format!("[app] hotkey hook failed: {}", e));
                None
            }
        };
        if !tray_ok {
            common::log("[app] tray icon add failed");
        }

        let dict = Dict::load();
        let history = History::load();
        let session_hotkey = cfg.hotkey.clone();
        let mut app = Box::new(App {
            cfg,
            overlay,
            tray,
            state: State::Idle,
            sid: 0,
            cur_sid: 0,
            session_text: String::new(),
            pending_engine: None,
            hide_at: None,
            engine,
            sv,
            wp,
            session: None,
            inject_tx: itx,
            inject_cfg,
            tx,
            rx,
            level: Arc::new(AtomicI32::new(-1200)),
            hook,
            hwnd,
            quitting: false,
            timer_ms: 25,
            dict,
            history,
            session_hotkey,
            session_alt: false,
            last_active: Instant::now(),
            mic_lost: false,
        });
        app.preload_engine();
        Ok(app)
    }

    pub fn push(&self, ev: Event) {
        self.tx.send(ev);
    }

    // ---- 引擎状态查询 ----
    fn engine_ready(&self) -> bool {
        match self.engine {
            EngineKind::SenseVoice | EngineKind::Parakeet => self.sv.ready.load(Ordering::SeqCst),
            EngineKind::Windows => self.wp.state.load(Ordering::SeqCst) == ST_READY,
        }
    }

    fn engine_loading(&self) -> bool {
        match self.engine {
            EngineKind::SenseVoice | EngineKind::Parakeet => self.sv.loading.load(Ordering::SeqCst),
            EngineKind::Windows => self.wp.state.load(Ordering::SeqCst) == ST_LOADING,
        }
    }

    fn engine_error(&self) -> Option<String> {
        match self.engine {
            EngineKind::SenseVoice | EngineKind::Parakeet => mlock(&self.sv.error).clone(),
            EngineKind::Windows => self.wp.error_text(),
        }
    }

    fn engine_display(&self) -> &'static str {
        match self.engine {
            EngineKind::SenseVoice => "SenseVoice 中文",
            EngineKind::Parakeet => "Parakeet 英文",
            EngineKind::Windows => "Windows 语音包",
        }
    }

    fn preload_engine(&mut self) {
        match self.engine {
            EngineKind::SenseVoice | EngineKind::Parakeet => {
                if self.sv.ready.load(Ordering::SeqCst) || self.sv.loading.load(Ordering::SeqCst) {
                    return;
                }
                self.sv.loading.store(true, Ordering::SeqCst);
                let gen = self.sv.gen.fetch_add(1, Ordering::SeqCst) + 1;
                spawn_local_load(self.cfg.clone(), engine_name_of(self.engine), self.sv.clone(), self.tx.clone(), gen);
            }
            EngineKind::Windows => {
                wpack::preload(&self.wp, self.cfg.culture.clone());
            }
        }
    }

    // ---- 定时轮询 ----
    pub fn poll(&mut self) {
        if self.quitting {
            return;
        }
        let events: Vec<Event> = self.rx.try_iter().collect();
        for ev in events {
            if self.quitting {
                return;
            }
            self.handle(ev);
        }
        if self.state == State::Recording && self.cfg.overlay_enabled {
            let db = self.level.load(Ordering::Relaxed) as f32 / 10.0;
            self.overlay.set_level(db);
        }
        // 双击浮窗回到底部：清掉配置里保存的坐标，之后都按默认位置显示
        if self.overlay.take_reset() {
            if self.cfg.overlay_x.is_some() || self.cfg.overlay_y.is_some() {
                self.cfg.overlay_x = None;
                self.cfg.overlay_y = None;
                config::save(&self.cfg);
                common::log("[overlay] position reset to default (bottom center)");
            }
        }
        if let Some((x, y)) = self.overlay.take_drag_end() {
            if self.cfg.overlay_x != Some(x) || self.cfg.overlay_y != Some(y) {
                self.cfg.overlay_x = Some(x);
                self.cfg.overlay_y = Some(y);
                config::save(&self.cfg);
                common::log(format!("[overlay] position saved: ({}, {})", x, y));
            }
        }
        // 录音中监控麦克风：被拔掉/驱动失效后自动重连，继续同一轮听写
        if self.state == State::Recording {
            let mic_ev = self.session.as_mut().map(|s| s.maintain());
            if let Some(ev) = mic_ev {
                match ev {
                    MicEvent::Ok => {}
                    MicEvent::Lost => {
                        if !self.mic_lost {
                            self.mic_lost = true;
                            common::log("[app] microphone lost, reconnecting...");
                            if self.cfg.overlay_enabled {
                                self.overlay.set_status("麦克风已断开，正在重连…", "#fbbf24", Some("插回麦克风后自动继续"), "#fbbf24");
                            }
                        }
                    }
                    MicEvent::Reconnected => {
                        if self.mic_lost {
                            self.mic_lost = false;
                            common::log("[app] microphone reconnected, dictation continues");
                            if self.cfg.overlay_enabled {
                                let disp = self.engine_display();
                                let hk = common::pretty_hotkey(&self.session_hotkey);
                                let st = format!("{} · 正在听写（麦克风已重连）", disp);
                                let hint = format!("再按 {} 结束", hk);
                                self.overlay.set_status(&st, "#22c55e", Some(&hint), "#22c55e");
                            }
                        }
                    }
                }
            }
        }
        // 低内存模式：空闲达到设定分钟数后释放模型内存；下次按热键会自动重新加载
        if self.state == State::Idle && self.cfg.idle_unload_minutes > 0 && self.engine_ready() && !self.engine_loading() {
            let need = Duration::from_secs(self.cfg.idle_unload_minutes as u64 * 60);
            if self.last_active.elapsed() >= need {
                self.unload_idle_engine();
            }
        }
        if let Some(t) = self.hide_at {
            if Instant::now() >= t {
                if self.overlay.is_dragging() {
                    // 正在拖动浮窗时先不隐藏，松手后再走隐藏倒计时
                    self.hide_at = Some(Instant::now() + Duration::from_millis(120));
                } else {
                    self.hide_at = None;
                    if self.state == State::Idle {
                        self.overlay.hide();
                    }
                }
            }
        }
        // 自适应轮询间隔：完全空闲 500ms 一次（每秒 2 次唤醒，省电）；浮窗待隐藏 50ms；
        // 听写/加载等待/收尾 25ms 保证电平条与结果响应顺滑。
        // （热键、托盘点击、会话事件都有直接消息/通道即时处理，不受空闲间隔影响）
        let want_ms: u32 = match (self.state, self.hide_at.is_some()) {
            (State::Idle, false) => 500,
            (State::Idle, true) => 50,
            _ => 25,
        };
        if want_ms != self.timer_ms {
            self.timer_ms = want_ms;
            unsafe {
                SetTimer(self.hwnd, 1 /* main.rs 的 TIMER_ID */, want_ms, core::ptr::null());
            }
        }
    }

    /// 低内存模式：卸载当前常驻模型（本地模型释放 Arc，Windows 语音包结束常驻 PowerShell 进程）
    fn unload_idle_engine(&mut self) {
        match self.engine {
            EngineKind::SenseVoice | EngineKind::Parakeet => {
                if !self.sv.ready.load(Ordering::SeqCst) && mlock(&self.sv.rec).is_none() {
                    self.last_active = Instant::now();
                    return;
                }
                self.sv.gen.fetch_add(1, Ordering::SeqCst);
                *mlock(&self.sv.rec) = None;
                *mlock(&self.sv.error) = None;
                self.sv.ready.store(false, Ordering::SeqCst);
                self.sv.loading.store(false, Ordering::SeqCst);
                common::log(format!("[memory] idle unload: released {} model", self.engine_display()));
            }
            EngineKind::Windows => {
                wpack::unload(&self.wp);
            }
        }
        self.last_active = Instant::now();
    }

    fn schedule_hide(&mut self, ms: u64) {
        self.hide_at = Some(Instant::now() + Duration::from_millis(ms));
    }

    fn cancel_hide(&mut self) {
        self.hide_at = None;
    }

    // ---- 热键逻辑 ----
    fn set_session_hotkey(&mut self, alt: bool) {
        let use_alt = alt && !self.cfg.alt_hotkey.trim().is_empty();
        self.session_alt = use_alt;
        self.session_hotkey = if use_alt { self.cfg.alt_hotkey.clone() } else { self.cfg.hotkey.clone() };
    }

    fn on_hotkey(&mut self) {
        match self.state {
            State::Idle => {
                self.set_session_hotkey(false);
                self.start_session();
            }
            State::Arming => {
                self.state = State::Idle;
                self.schedule_hide(10);
            }
            State::Recording => self.stop_session(),
            State::Finishing => {}
        }
    }

    fn on_hotkey_alt(&mut self) {
        match self.state {
            State::Idle => {
                self.set_session_hotkey(true);
                self.start_session();
            }
            _ => self.on_hotkey(),
        }
    }

    fn start_session(&mut self) {
        if self.state != State::Idle {
            return;
        }
        // 主热键始终使用配置的主引擎；英文热键临时切到 Parakeet 英文引擎（不修改保存的主引擎）
        let alt = self.session_alt && !self.cfg.alt_hotkey.trim().is_empty();
        let target = if alt { EngineKind::Parakeet } else { engine_kind_of(&self.cfg.engine) };
        if target != self.engine {
            common::log(format!(
                "[app] hotkey engine switch: {} -> {} ({})",
                engine_display_of(self.engine),
                engine_display_of(target),
                if alt { "english hotkey" } else { "main hotkey" }
            ));
            self.switch_active_engine(target);
        }
        // 上次加载失败则再试一次
        if self.engine_error().is_some() && !self.engine_ready() && !self.engine_loading() {
            match self.engine {
                EngineKind::SenseVoice | EngineKind::Parakeet => *mlock(&self.sv.error) = None,
                EngineKind::Windows => *mlock(&self.wp.error) = None,
            }
            self.preload_engine();
        }
        if self.engine_error().is_some() && !self.engine_ready() && !self.engine_loading() {
            let err = self.engine_error().unwrap_or_default();
            self.overlay.flash_error(&format!("引擎不可用：{}", err));
            self.schedule_hide(4000);
            return;
        }
        // 还没开始加载（极少见）就先触发加载
        if !self.engine_ready() && !self.engine_loading() && self.engine_error().is_none() {
            match self.engine {
                EngineKind::SenseVoice | EngineKind::Parakeet => self.preload_engine(),
                EngineKind::Windows => {
                    if self.wp.state.load(Ordering::SeqCst) == ST_NOT_LOADED {
                        self.preload_engine();
                    }
                }
            }
        }

        self.sid += 1;
        let sid = self.sid;
        self.cur_sid = sid;
        self.session_text.clear();
        self.cancel_hide();

        if !self.engine_ready() {
            self.state = State::Arming;
            let hk = common::pretty_hotkey(&self.session_hotkey);
            if self.cfg.overlay_enabled {
                let disp = self.engine_display();
                self.overlay.begin(disp, &hk);
                let hint = format!("再按 {} 取消", hk);
                self.overlay.set_status("正在加载引擎，请稍候…", "#fbbf24", Some(&hint), "#fbbf24");
            }
            // 不再起 30ms 轮询线程：模型/语音包加载完成时会发 SvLoadDone / WpReady 事件，
            // 主线程收到后调用 on_armed 立即开始录音。
            return;
        }
        self.begin_session(sid);
    }

    fn begin_session(&mut self, sid: u64) {
        let hk = common::pretty_hotkey(&self.session_hotkey);
        let disp = self.engine_display();
        let fg_warn = foreground_warning();
        self.mic_lost = false;
        // 电平归零，避免刚开始的一瞬显示上一轮残留的满格电平
        self.level.store(-1200, Ordering::Relaxed);
        match self.engine {
            EngineKind::SenseVoice | EngineKind::Parakeet => {
                let rec = mlock(&self.sv.rec).clone();
                let Some(rec) = rec else {
                    self.state = State::Idle;
                    let err = self.engine_error().unwrap_or_else(|| "模型尚未加载完成".into());
                    self.overlay.flash_error(&format!("无法开始录音：{}", err));
                    self.schedule_hide(4000);
                    return;
                };
                let mut params = SessionParams::from_cfg(&self.cfg);
                params.tag = if self.engine == EngineKind::Parakeet { "parakeet" } else { "sensevoice" };
                // 先让浮窗出现（ShowWindow 立即返回，绘制在下一轮消息循环），再去打开麦克风，热键响应更跟手
                if self.cfg.overlay_enabled {
                    self.overlay.begin_with_hint(disp, &hk, fg_warn);
                }
                let res = session::start_session(
                    rec,
                    params,
                    self.cfg.input_device.clone(),
                    self.tx.clone(),
                    sid,
                    self.level.clone(),
                );
                match res {
                    Ok(s) => {
                        self.session = Some(s);
                        self.state = State::Recording;
                        self.tray.set_recording(true);
                    }
                    Err(e) => {
                        common::log(format!("[app] start_session failed: {}", e));
                        self.state = State::Idle;
                        self.overlay.flash_error(&format!("无法开始录音：{}", e));
                        self.schedule_hide(4000);
                    }
                }
            }
            EngineKind::Windows => {
                if self.cfg.overlay_enabled {
                    self.overlay.begin_with_hint(disp, &hk, fg_warn);
                }
                match wpack::start_session(&self.wp, sid) {
                    Ok(()) => {
                        self.state = State::Recording;
                        self.tray.set_recording(true);
                    }
                    Err(e) => {
                        common::log(format!("[app] start_session failed: {}", e));
                        self.state = State::Idle;
                        self.overlay.flash_error(&format!("无法开始录音：{}", e));
                        self.schedule_hide(4000);
                    }
                }
            }
        }
    }

    fn stop_session(&mut self) {
        if self.state != State::Recording {
            return;
        }
        self.state = State::Finishing;
        self.tray.set_recording(false);
        if self.cfg.overlay_enabled {
            self.overlay.set_status("正在收尾…", "#a1a1aa", Some("请稍候"), "#22c55e");
        }
        match self.engine {
            EngineKind::SenseVoice | EngineKind::Parakeet => {
                if let Some(s) = self.session.as_mut() {
                    s.stop();
                }
            }
            EngineKind::Windows => wpack::stop_session(&self.wp),
        }
    }

    // ---- 会话事件 ----
    fn on_partial(&mut self, sid: u64, text: String) {
        if sid != self.cur_sid || self.state != State::Recording {
            return;
        }
        if self.cfg.overlay_enabled {
            self.overlay.set_interim(&text);
        }
    }

    fn on_final(&mut self, sid: u64, text: String) {
        if sid != self.cur_sid || !matches!(self.state, State::Recording | State::Finishing) {
            return;
        }
        let raw = text.trim();
        // 纯标点（如静音时模型输出的“。”）不算有效内容，不注入也不进历史
        if !raw.chars().any(|c| c.is_alphanumeric()) {
            return;
        }
        // 本地纠错词典 / 热词表：文件改过会自动重载
        let corrected = self.dict.apply(raw);
        let text = corrected.trim().to_string();
        if !text.chars().any(|c| c.is_alphanumeric()) {
            return;
        }
        self.history.push(&text);
        self.session_text.push_str(&text);
        if self.cfg.overlay_enabled {
            self.overlay.add_final(&text);
        }
        let _ = self.inject_tx.send(Some(text));
    }

    fn on_error(&mut self, sid: u64, msg: String) {
        if sid != self.cur_sid {
            return;
        }
        common::log(format!("[app] engine error: {}", msg));
        self.last_active = Instant::now();
        self.mic_lost = false;
        self.overlay.flash_error(&format!("出错了：{}", msg));
        self.schedule_hide(4000);
        if matches!(self.state, State::Recording | State::Finishing) {
            self.state = State::Idle;
            self.cur_sid = u64::MAX;
            self.tray.set_recording(false);
            match self.engine {
                EngineKind::SenseVoice | EngineKind::Parakeet => {
                    if let Some(s) = self.session.as_mut() {
                        s.stop();
                    }
                }
                EngineKind::Windows => wpack::stop_session(&self.wp),
            }
        }
    }

    fn on_done(&mut self, sid: u64) {
        if sid != self.cur_sid || !matches!(self.state, State::Recording | State::Finishing) {
            return;
        }
        self.state = State::Idle;
        self.session = None;
        self.mic_lost = false;
        self.last_active = Instant::now();
        self.tray.set_recording(false);
        let has_text = !self.session_text.trim().is_empty();
        if self.cfg.overlay_enabled && self.overlay.visible {
            self.overlay.finish(has_text);
            self.schedule_hide(if has_text { 1600 } else { 2200 });
        }
        if let Some(name) = self.pending_engine.take() {
            self.set_engine(&name);
        }
    }

    fn on_armed(&mut self, sid: u64) {
        if self.state != State::Arming || sid != self.cur_sid {
            return;
        }
        if self.engine_ready() {
            self.begin_session(sid);
        } else if !self.engine_loading() {
            if let Some(err) = self.engine_error() {
                self.state = State::Idle;
                self.overlay.flash_error(&format!("加载失败：{}", err));
                self.schedule_hide(4000);
            }
        }
    }

    // ---- 引擎 / 输入方式切换 ----
    /// 切换当前常驻引擎（轻量策略：不保留双模型缓存，先释放旧的再加载新的）
    fn switch_active_engine(&mut self, new_kind: EngineKind) {
        let is_local = |k: EngineKind| matches!(k, EngineKind::SenseVoice | EngineKind::Parakeet);
        if new_kind == self.engine {
            // 选的还是同一个引擎：若上次加载失败、被空闲卸载或进程掉了，这里重启一次加载
            if is_local(new_kind) {
                if !self.sv.ready.load(Ordering::SeqCst) && !self.sv.loading.load(Ordering::SeqCst) {
                    *mlock(&self.sv.error) = None;
                    self.preload_engine();
                }
            } else {
                let st = self.wp.state.load(Ordering::SeqCst);
                if st != ST_LOADING && st != ST_READY {
                    *mlock(&self.wp.error) = None;
                    wpack::preload(&self.wp, self.cfg.culture.clone());
                }
            }
            return;
        }
        let old_kind = self.engine;
        self.engine = new_kind;
        // 本地模型（SenseVoice / Parakeet）无论切到哪个引擎都先释放旧 Recognizer
        self.sv.gen.fetch_add(1, Ordering::SeqCst);
        *mlock(&self.sv.error) = None;
        *mlock(&self.sv.rec) = None;
        self.sv.ready.store(false, Ordering::SeqCst);
        self.sv.loading.store(false, Ordering::SeqCst);
        if old_kind == EngineKind::Windows && new_kind != EngineKind::Windows {
            wpack::unload(&self.wp);
            *mlock(&self.wp.error) = None;
        }
        if is_local(new_kind) {
            self.preload_engine();
        } else {
            *mlock(&self.wp.error) = None;
            wpack::preload(&self.wp, self.cfg.culture.clone());
        }
    }

    fn set_engine(&mut self, name: &str) {
        if name != "sensevoice" && name != "parakeet" && name != "windows" {
            return;
        }
        self.cfg.engine = name.to_string();
        config::save(&self.cfg);
        if matches!(self.state, State::Recording | State::Arming) {
            self.pending_engine = Some(name.to_string());
            return;
        }
        self.switch_active_engine(engine_kind_of(name));
        common::log(format!("[app] engine -> {}", name));
    }

    fn set_method(&mut self, method: &str) {
        if method != "paste" && method != "type" {
            return;
        }
        self.cfg.output_method = method.to_string();
        config::save(&self.cfg);
        {
            let mut c = mlock(&self.inject_cfg);
            c.method = method.to_string();
        }
        common::log(format!("[app] output method -> {}", method));
    }

    fn handle(&mut self, ev: Event) {
        match ev {
            Event::Hotkey => self.on_hotkey(),
            Event::HotkeyAlt => self.on_hotkey_alt(),
            Event::Armed(sid) => self.on_armed(sid),
            Event::Partial(sid, text) => self.on_partial(sid, text),
            Event::Final(sid, text) => self.on_final(sid, text),
            Event::Error(sid, msg) => self.on_error(sid, msg),
            Event::InjectError(msg) => {
                common::log(format!("[app] inject error: {}", msg));
                // 听写中不打断浮窗状态（开始时已提示管理员/全屏窗口）；结束后再提示复制到剪贴板
                self.notify_error(&msg);
            }
            Event::Done(sid) => self.on_done(sid),
            Event::SetEngine(name) => self.set_engine(&name),
            Event::SetMethod(m) => self.set_method(&m),
            Event::Quit => self.quit(),
            Event::SvLoadDone | Event::WpReady => {
                // 模型加载完成也算一次活跃，避免刚加载完就被低内存模式立刻卸载
                self.last_active = Instant::now();
                // 正在等待引擎加载（Arming）时立即开始录音，省掉轮询等待
                if self.state == State::Arming {
                    self.on_armed(self.cur_sid);
                }
            }
        }
    }

    // ---- 菜单 / 设置 / 清理 ----
    fn notify(&mut self, msg: &str) {
        // 听写中不弹 toast：toast 会清空当前听写文字并改掉“正在听写”状态，干扰录音界面
        if self.cfg.overlay_enabled && self.state != State::Recording {
            self.overlay.toast(msg);
            self.schedule_hide(1800);
        }
    }

    fn notify_error(&mut self, msg: &str) {
        if self.cfg.overlay_enabled && self.state != State::Recording {
            self.overlay.flash_error(msg);
            self.schedule_hide(5000);
        }
    }

    fn current_text(&self) -> String {
        let t = self.overlay.text();
        if !t.is_empty() {
            t.to_string()
        } else {
            self.session_text.clone()
        }
    }

    fn copy_to_clipboard(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        match inject::set_clipboard_text(text) {
            Ok(()) => {
                common::log("[app] copied text to clipboard");
                self.notify("已复制到剪贴板");
            }
            Err(e) => {
                common::log(format!("[app] copy failed: {}", e));
                self.notify_error(&format!("复制失败：{}", e));
            }
        }
    }

    fn reset_overlay_position(&mut self) {
        self.cfg.overlay_x = None;
        self.cfg.overlay_y = None;
        config::save(&self.cfg);
        self.overlay.reset_position();
        common::log("[app] overlay position reset to default");
        self.notify("浮窗已回到底部居中");
    }

    fn add_hotword_text(&mut self, word: &str) {
        match dict::add_hotword(word) {
            Ok(()) => {
                self.dict.reload_now();
                if common::log_text_enabled() {
                    common::log(format!("[app] hotword added: {:?}", word));
                } else {
                    common::log("[app] hotword added (text hidden)");
                }
                self.notify(&format!("已加入热词：{}", word));
            }
            Err(e) => {
                common::log(format!("[app] add hotword failed: {}", e));
                self.notify_error(&format!("添加热词失败：{}", e));
            }
        }
    }

    fn add_current_as_hotword(&mut self) {
        let raw = self.current_text();
        let t = raw.trim().to_string();
        let single_line = !t.is_empty() && !t.chars().any(|c| c == '\n' || c == '\r' || c == '\t');
        let len = t.chars().count();
        let has_punct = t.chars().any(|c| matches!(c, '，' | '。' | '！' | '？' | ',' | '.' | '!' | '?' | '；' | ';' | '：' | ':'));
        if single_line && (2..=20).contains(&len) && !has_punct {
            self.add_hotword_text(&t);
            return;
        }
        // 当前文字太长或带标点：打开输入框让用户截取/修改要加入的热词
        let prefill = if single_line && len <= 32 { t.as_str() } else { "" };
        if let Some((word, _)) = crate::dictdlg::show(self.hwnd, false, prefill) {
            self.add_hotword_text(&word);
        }
    }

    fn add_correction_dialog(&mut self) {
        if let Some((from, to)) = crate::dictdlg::show(self.hwnd, true, "") {
            match dict::add_replace(&from, &to, true) {
                Ok(()) => {
                    self.dict.reload_now();
                    if common::log_text_enabled() {
                        common::log(format!("[app] dict correction added: {:?} -> {:?}", from, to));
                    } else {
                        common::log("[app] dict correction added (text hidden)");
                    }
                    self.notify(&format!("已加入纠错：{} → {}", from, to));
                }
                Err(e) => {
                    common::log(format!("[app] add correction failed: {}", e));
                    self.notify_error(&format!("添加纠错失败：{}", e));
                }
            }
        }
    }

    pub fn show_tray_menu(&mut self) {
        let autostart_on = autostart::enabled();
        let has_current = !self.current_text().is_empty();
        let cmd = self.tray.show_menu(
            &self.cfg.engine,
            &self.cfg.output_method,
            autostart_on,
            self.history.items(),
            has_current,
        );
        self.dispatch_command(cmd);
    }

    pub fn readd_tray(&mut self) -> bool {
        self.tray.readd()
    }

    /// 浮窗右键菜单（由主窗口收到 WM_APP_OVERLAY_MENU 后调用）
    pub fn show_overlay_menu(&mut self) {
        let idle = self.state == State::Idle;
        let has_current = !self.current_text().is_empty();
        let history: &[String] = if idle { self.history.items() } else { &[] };
        let cmd = crate::ui::show_overlay_menu(self.hwnd, &self.cfg.engine, history, has_current, idle);
        self.dispatch_command(cmd);
    }

    fn dispatch_command(&mut self, raw_cmd: i32) {
        let Some(cmd) = menu_command(raw_cmd) else { return };
        if let Some(idx) = cmd.strip_prefix("history_paste:").and_then(|s| s.parse::<usize>().ok()) {
            if self.state != State::Idle {
                return;
            }
            if let Some(text) = self.history.get(idx).map(|s| s.to_string()) {
                common::log(format!("[app] paste history #{}", idx + 1));
                let _ = self.inject_tx.send(Some(text));
            }
            return;
        }
        if let Some(idx) = cmd.strip_prefix("history_copy:").and_then(|s| s.parse::<usize>().ok()) {
            if let Some(text) = self.history.get(idx).map(|s| s.to_string()) {
                self.copy_to_clipboard(&text);
            }
            return;
        }
        match cmd.as_str() {
            "toggle" => self.push(Event::Hotkey),
            "engine:sensevoice" => self.push(Event::SetEngine("sensevoice".into())),
            "engine:parakeet" => self.push(Event::SetEngine("parakeet".into())),
            "engine:windows" => self.push(Event::SetEngine("windows".into())),
            "method:paste" => self.push(Event::SetMethod("paste".into())),
            "method:type" => self.push(Event::SetMethod("type".into())),
            "autostart" => match autostart::toggle() {
                Ok(true) => common::log("[app] autostart turned ON"),
                Ok(false) => common::log("[app] autostart turned OFF"),
                Err(e) => common::log(format!("[app] autostart toggle failed: {}", e)),
            },
            "settings" => self.open_settings(),
            "about" => crate::ui::show_about(self.hwnd),
            "clean_cache" => self.ask_clean_cache(),
            "copy_current" => {
                let text = self.current_text();
                self.copy_to_clipboard(&text);
            }
            "paste_current" => {
                if self.state == State::Idle {
                    let text = self.current_text();
                    if !text.is_empty() {
                        common::log("[app] re-paste current text");
                        let _ = self.inject_tx.send(Some(text));
                    }
                }
            }
            "overlay_reset" => self.reset_overlay_position(),
            "overlay_hide" => {
                self.cancel_hide();
                self.overlay.hide();
            }
            "add_hotword_current" => self.add_current_as_hotword(),
            "add_correction" => self.add_correction_dialog(),
            "quit" => self.push(Event::Quit),
            _ => {}
        }
    }

    fn ask_clean_cache(&mut self) {
        let yes = unsafe {
            let t = common::wide(
                "将退出“扶摇语音”并清理模型 / 运行库缓存（%LOCALAPPDATA%\\WinHVoiceInput）。\n\n\
不会删除 扶摇语音.exe、config.json、dict.json 和听写历史。\n\
下次启动时会从 exe 里重新解压，大约需要几秒。\n\n确定继续吗？",
            );
            let c = common::wide("清理缓存 · 扶摇语音");
            MessageBoxW(
                self.hwnd,
                t.as_ptr(),
                c.as_ptr(),
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
            ) == IDYES
        };
        if !yes {
            return;
        }
        match cleanup::schedule_cache_cleanup() {
            Ok(root) => {
                common::log(format!("[app] clean cache scheduled: {}", root.display()));
                self.push(Event::Quit);
            }
            Err(e) => {
                common::log(format!("[app] clean cache failed: {}", e));
                self.notify_error(&e);
            }
        }
    }

    fn open_settings(&mut self) {
        if self.state != State::Idle {
            unsafe {
                let t = common::wide("请先按主快捷键结束当前听写，再打开设置。");
                let c = common::wide("扶摇语音 · 设置");
                MessageBoxW(self.hwnd, t.as_ptr(), c.as_ptr(), MB_OK | MB_ICONINFORMATION);
            }
            return;
        }
        let autostart_on = autostart::enabled();
        let res = crate::settings::show(self.cfg.clone(), autostart_on);
        // 设置里的规则管理器 / 导入备份可能改了 dict.json，回来先立刻重载
        self.dict.reload_now();
        let Some(res) = res else {
            common::log("[app] settings cancelled");
            return;
        };
        self.apply_settings(res);
    }

    fn apply_settings(&mut self, res: crate::settings::SettingsResult) {
        if res.clean_cache {
            if res.uninstall {
                if let Err(e) = autostart::set(false) {
                    common::log(format!("[app] uninstall autostart off failed: {}", e));
                }
            }
            match cleanup::schedule_cache_cleanup() {
                Ok(root) => common::log(format!("[app] settings cleanup scheduled: {}", root.display())),
                Err(e) => {
                    common::log(format!("[app] settings cleanup failed: {}", e));
                    unsafe {
                        let t = common::wide(&e);
                        let c = common::wide("扶摇语音");
                        MessageBoxW(self.hwnd, t.as_ptr(), c.as_ptr(), MB_OK | MB_ICONWARNING);
                    }
                }
            }
            self.push(Event::Quit);
            return;
        }
        let old_engine = self.cfg.engine.clone();
        let old_overlay = self.cfg.overlay_enabled;
        let reset_overlay = res.reset_overlay;
        self.cfg = res.cfg;
        if reset_overlay {
            self.cfg.overlay_x = None;
            self.cfg.overlay_y = None;
        }
        config::save(&self.cfg);
        common::set_log_text(self.cfg.log_text);
        self.dict.reload_now();
        {
            let mut c = mlock(&self.inject_cfg);
            c.method = self.cfg.output_method.clone();
            c.restore = self.cfg.restore_clipboard;
            c.press_enter = self.cfg.press_enter;
        }
        // 开机自启状态与用户勾选不一致时才写注册表
        if res.autostart != autostart::enabled() {
            if let Err(e) = autostart::set(res.autostart) {
                common::log(format!("[app] autostart apply failed: {}", e));
            }
        }
        // 重建全局热键（主快捷键 / 英文快捷键可能改了）
        if let Some(h) = self.hook.take() {
            h.stop();
        }
        let mut hook_err: Option<String> = None;
        match hook::start(&self.cfg.hotkey, &self.cfg.alt_hotkey, self.hwnd) {
            Ok(h) => {
                self.hook = Some(h);
                common::log(format!(
                    "[app] hotkeys re-hooked: main={} alt={}",
                    self.cfg.hotkey,
                    if self.cfg.alt_hotkey.is_empty() { "(off)" } else { &self.cfg.alt_hotkey }
                ));
            }
            Err(e) => {
                common::log(format!("[app] hotkey re-hook failed: {}", e));
                hook_err = Some(e);
            }
        }
        self.tray.set_hotkey_text(&tray_hotkey_text(&self.cfg));
        self.last_active = Instant::now();
        self.session_alt = false;
        self.session_hotkey = self.cfg.hotkey.clone();
        if reset_overlay {
            self.overlay.reset_position();
        }
        if old_overlay && !self.cfg.overlay_enabled {
            self.cancel_hide();
            self.overlay.hide();
        }
        if matches!(self.state, State::Recording | State::Arming) {
            if self.cfg.engine != old_engine {
                self.pending_engine = Some(self.cfg.engine.clone());
            }
        } else if self.cfg.engine != old_engine {
            self.switch_active_engine(engine_kind_of(&self.cfg.engine));
            common::log(format!("[app] engine -> {}", self.cfg.engine));
        }
        common::log(format!(
            "[app] settings applied: engine={} hotkey={} alt={} method={} overlay={} idle_unload={} adaptive_silence={} log_text={}",
            self.cfg.engine,
            self.cfg.hotkey,
            self.cfg.alt_hotkey,
            self.cfg.output_method,
            self.cfg.overlay_enabled,
            self.cfg.idle_unload_minutes,
            self.cfg.adaptive_silence,
            self.cfg.log_text
        ));
        if let Some(err) = hook_err {
            let msg = format!("设置已保存，但热键注册失败：{}（可能被其他程序占用）", err);
            if self.cfg.overlay_enabled {
                self.overlay.flash_error(&msg);
                self.schedule_hide(5000);
            } else {
                unsafe {
                    let t = common::wide(&msg);
                    let c = common::wide("扶摇语音 · 设置");
                    MessageBoxW(self.hwnd, t.as_ptr(), c.as_ptr(), MB_OK | MB_ICONWARNING);
                }
            }
        } else {
            self.notify("设置已保存并生效");
        }
    }

    pub fn quit(&mut self) {
        common::log("[app] quit");
        self.quitting = true;
        self.cancel_hide();
        if let Some(h) = self.hook.take() {
            h.stop();
        }
        if let Some(mut s) = self.session.take() {
            s.stop();
        }
        wpack::shutdown(&self.wp);
        self.tray.remove();
        let _ = self.inject_tx.send(None);
        unsafe {
            PostQuitMessage(0);
        }
    }
}