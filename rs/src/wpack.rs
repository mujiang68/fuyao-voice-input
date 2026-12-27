//! Windows 本地语音包引擎（System.Speech）：拉起一段内置 PowerShell 脚本做常驻识别进程
use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use crate::app::{Event, EventTx};
use crate::common;
use crate::payload;
use crate::win::CREATE_NO_WINDOW;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

const SCRIPT: &str = include_str!("../../win_dictation.ps1");

pub const ST_NOT_LOADED: u8 = 0;
pub const ST_LOADING: u8 = 1;
pub const ST_READY: u8 = 2;
pub const ST_ERROR: u8 = 3;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct WpShared {
    pub tx: Mutex<EventTx>,
    pub state: AtomicU8,
    pub error: Mutex<Option<String>>,
    pub sid: AtomicU64,
    pub stopping: AtomicBool,
    pub done_sent: AtomicBool,
    pub unloading: AtomicBool,
    /// 进程生命周期代数：每次拉起/卸载自增，旧进程的 reader 线程发现代数不符就不再改状态、不发事件
    pub gen: AtomicU64,
    /// 串行化“拉起进程 / 卸载进程”的状态切换（锁顺序：lifecycle → child / stdin）
    pub lifecycle: Mutex<()>,
    pub stdin: Mutex<Option<ChildStdin>>,
    pub child: Mutex<Option<Child>>,
}

impl WpShared {
    pub fn new(tx: EventTx) -> Arc<WpShared> {
        Arc::new(WpShared {
            tx: Mutex::new(tx),
            state: AtomicU8::new(ST_NOT_LOADED),
            error: Mutex::new(None),
            sid: AtomicU64::new(u64::MAX),
            stopping: AtomicBool::new(false),
            done_sent: AtomicBool::new(false),
            unloading: AtomicBool::new(false),
            gen: AtomicU64::new(0),
            lifecycle: Mutex::new(()),
            stdin: Mutex::new(None),
            child: Mutex::new(None),
        })
    }

    pub fn send(&self, ev: Event) {
        let tx = lock(&self.tx);
        tx.send(ev);
    }

    pub fn error_text(&self) -> Option<String> {
        lock(&self.error).clone()
    }
}

fn script_path() -> Option<PathBuf> {
    payload::materialize_bytes("scripts", "win_dictation.ps1", SCRIPT.as_bytes())
        .or_else(|| {
            let p = common::base_dir().join("win_dictation.ps1");
            if p.exists() { Some(p) } else { None }
        })
}

pub fn preload(shared: &Arc<WpShared>, culture: String) {
    let st = shared.state.load(Ordering::SeqCst);
    if st == ST_LOADING || st == ST_READY {
        return;
    }
    shared.state.store(ST_LOADING, Ordering::SeqCst);
    shared.unloading.store(false, Ordering::SeqCst);
    *lock(&shared.error) = None;
    // 新一代进程：旧进程（如果还没退干净）的 reader 线程会因代数不符自动失声
    let my_gen = shared.gen.fetch_add(1, Ordering::SeqCst) + 1;
    let sh = shared.clone();
    thread::spawn(move || start_proc(sh, culture, my_gen));
}

fn start_proc(sh: Arc<WpShared>, culture: String, my_gen: u64) {
    let life = lock(&sh.lifecycle);
    if sh.gen.load(Ordering::SeqCst) != my_gen {
        return; // 还没开始拉起就被卸载/被更新的一代取代了
    }
    {
        let mut cg = lock(&sh.child);
        if let Some(ch) = cg.as_mut() {
            // 理论上不该有存活旧进程；万一有（例如上次出错没退），先结束它再重新拉起，避免卡在 LOADING
            if matches!(ch.try_wait(), Ok(None)) {
                let _ = ch.kill();
                let _ = ch.wait();
            }
        }
        *cg = None;
    }
    let script = match script_path() {
        Some(p) => p,
        None => {
            *lock(&sh.error) = Some("找不到 win_dictation.ps1".into());
            sh.state.store(ST_ERROR, Ordering::SeqCst);
            drop(life);
            sh.send(Event::WpReady);
            return;
        }
    };
    let sysroot = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    let ps = format!("{}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe", sysroot);
    let mut cmd = Command::new(&ps);
    cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .args(["-Culture", &culture])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    match cmd.spawn() {
        Ok(mut child) => {
            let stdin = child.stdin.take();
            let stdout = child.stdout.take();
            if sh.gen.load(Ordering::SeqCst) != my_gen {
                // 拉起期间被卸载/换代：立刻结束刚创建的进程，不写共享状态
                let _ = child.kill();
                let _ = child.wait();
                drop(life);
                return;
            }
            *lock(&sh.stdin) = stdin;
            *lock(&sh.child) = Some(child);
            drop(life);
            thread::spawn(move || reader_thread(sh, stdout, my_gen));
        }
        Err(e) => {
            if sh.gen.load(Ordering::SeqCst) == my_gen {
                common::log(format!("[windows-pack] spawn failed: {}", e));
                *lock(&sh.error) = Some(e.to_string());
                sh.state.store(ST_ERROR, Ordering::SeqCst);
                drop(life);
                sh.send(Event::WpReady);
            }
        }
    }
}

fn finish_done(sh: &Arc<WpShared>) {
    if !sh.stopping.load(Ordering::SeqCst) {
        return;
    }
    if sh.done_sent.swap(true, Ordering::SeqCst) {
        return;
    }
    let sid = sh.sid.load(Ordering::SeqCst);
    sh.send(Event::Done(sid));
}

fn reader_thread(sh: Arc<WpShared>, stdout: Option<ChildStdout>, my_gen: u64) {
    if let Some(out) = stdout {
        let reader = BufReader::new(out);
        for line in reader.lines() {
            let line = match line {
                Ok(l) => l,
                Err(_) => break,
            };
            if sh.gen.load(Ordering::SeqCst) != my_gen {
                return; // 已被卸载或换代：旧进程的后续输出全部忽略，也不能改共享状态
            }
            let line = line.trim();
            if !line.starts_with('{') {
                continue;
            }
            let msg: Value = match serde_json::from_str(line) {
                Ok(v) => v,
                Err(_) => continue,
            };
            let typ = msg.get("type").and_then(|v| v.as_str()).unwrap_or("");
            match typ {
                "ready" => {
                    let _life = lock(&sh.lifecycle);
                    if sh.gen.load(Ordering::SeqCst) != my_gen {
                        return;
                    }
                    sh.state.store(ST_READY, Ordering::SeqCst);
                    *lock(&sh.error) = None;
                    drop(_life);
                    common::log("[windows-pack] ready");
                    sh.send(Event::WpReady);
                }
                "error" => {
                    let m = msg.get("message").and_then(|v| v.as_str()).unwrap_or("unknown error").to_string();
                    let was_ready;
                    {
                        let _life = lock(&sh.lifecycle);
                        if sh.gen.load(Ordering::SeqCst) != my_gen {
                            return;
                        }
                        common::log(format!("[windows-pack] error: {}", m));
                        was_ready = sh.state.load(Ordering::SeqCst) == ST_READY;
                        *lock(&sh.error) = Some(m.clone());
                        if !was_ready {
                            sh.state.store(ST_ERROR, Ordering::SeqCst);
                        }
                        let sid = sh.sid.load(Ordering::SeqCst);
                        sh.send(Event::Error(sid, m.clone()));
                    }
                    if !was_ready {
                        sh.send(Event::WpReady);
                    }
                }
                "partial" => {
                    if !sh.stopping.load(Ordering::SeqCst) {
                        let text = msg.get("text").and_then(|v| v.as_str()).unwrap_or("").to_string();
                        let sid = sh.sid.load(Ordering::SeqCst);
                        sh.send(Event::Partial(sid, text));
                    }
                }
                "final" => {
                    let text = msg.get("text").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let sid = sh.sid.load(Ordering::SeqCst);
                    sh.send(Event::Final(sid, text));
                }
                "stopped" | "canceled" => {
                    if sh.stopping.load(Ordering::SeqCst) {
                        finish_done(&sh);
                    }
                }
                _ => {}
            }
        }
    }
    // 进程结束（只处理属于当前这一代进程的退出）
    let _life = lock(&sh.lifecycle);
    if sh.gen.load(Ordering::SeqCst) != my_gen {
        return;
    }
    let was_ready = sh.state.load(Ordering::SeqCst) == ST_READY;
    let was_unloading = sh.unloading.swap(false, Ordering::SeqCst);
    sh.state.store(ST_NOT_LOADED, Ordering::SeqCst);
    *lock(&sh.stdin) = None;
    *lock(&sh.child) = None;
    if !was_ready && !was_unloading && lock(&sh.error).is_none() {
        *lock(&sh.error) = Some("语音识别进程意外退出".into());
    }
    if was_ready && !was_unloading {
        common::log("[windows-pack] process exited");
    }
    let need_done = sh.stopping.load(Ordering::SeqCst);
    drop(_life);
    sh.send(Event::WpReady);
    if need_done {
        finish_done(&sh);
    }
}

pub fn send_line(sh: &Arc<WpShared>, cmd: &str) {
    let mut g = lock(&sh.stdin);
    if let Some(s) = g.as_mut() {
        if let Err(e) = writeln!(s, "{}", cmd).and_then(|_| s.flush()) {
            common::log(format!("[windows-pack] send failed: {}", e));
        }
    }
}

pub fn start_session(sh: &Arc<WpShared>, sid: u64) -> Result<(), String> {
    if sh.state.load(Ordering::SeqCst) != ST_READY {
        return Err(sh
            .error_text()
            .unwrap_or_else(|| "Windows 语音识别尚未就绪，请稍候再试".to_string()));
    }
    sh.sid.store(sid, Ordering::SeqCst);
    sh.stopping.store(false, Ordering::SeqCst);
    sh.done_sent.store(false, Ordering::SeqCst);
    *lock(&sh.error) = None;
    send_line(sh, "start");
    Ok(())
}

pub fn stop_session(sh: &Arc<WpShared>) {
    sh.stopping.store(true, Ordering::SeqCst);
    send_line(sh, "stop");
    let sh2 = sh.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(2500));
        finish_done(&sh2);
    });
}

/// 低内存模式：空闲时卸载常驻的 PowerShell 识别进程，下次按热键再重新拉起
pub fn unload(sh: &Arc<WpShared>) {
    let st = sh.state.load(Ordering::SeqCst);
    if st == ST_NOT_LOADED && lock(&sh.child).is_none() {
        return;
    }
    send_line(sh, "quit");
    let child = {
        let _life = lock(&sh.lifecycle);
        // 先换一代：之后旧进程的 reader 线程不会再改状态/发事件，正在路上的拉起线程也会自行放弃
        sh.gen.fetch_add(1, Ordering::SeqCst);
        sh.unloading.store(true, Ordering::SeqCst);
        sh.stopping.store(false, Ordering::SeqCst);
        *lock(&sh.stdin) = None;
        sh.state.store(ST_NOT_LOADED, Ordering::SeqCst);
        *lock(&sh.error) = None;
        lock(&sh.child).take()
    };
    if let Some(mut ch) = child {
        thread::spawn(move || {
            let t0 = Instant::now();
            loop {
                match ch.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) => {
                        if t0.elapsed() > Duration::from_millis(800) {
                            let _ = ch.kill();
                            let _ = ch.wait();
                            break;
                        }
                        thread::sleep(Duration::from_millis(40));
                    }
                    Err(_) => break,
                }
            }
        });
    }
    common::log("[windows-pack] unloaded (idle)");
}

pub fn shutdown(sh: &Arc<WpShared>) {
    send_line(sh, "quit");
    let ch_opt = {
        let _life = lock(&sh.lifecycle);
        sh.unloading.store(true, Ordering::SeqCst);
        sh.gen.fetch_add(1, Ordering::SeqCst);
        *lock(&sh.stdin) = None;
        sh.state.store(ST_NOT_LOADED, Ordering::SeqCst);
        lock(&sh.child).take()
    };
    if let Some(mut ch) = ch_opt {
        thread::sleep(Duration::from_millis(150));
        if matches!(ch.try_wait(), Ok(None)) {
            let _ = ch.kill();
            let _ = ch.wait();
        }
    }
}