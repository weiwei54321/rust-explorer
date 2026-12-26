//! 開發用自動化（只在 debug 版）：在螢幕外開視窗、送合成輸入、截圖。
//!
//! explorer.exe --script "nav C:\Windows; settle; shot a.png; click 100,200; key Ctrl+A; text abc; shot b.png" [--size 1920x1030]
//!
//! 指令（以 `;` 分隔）：
//!   nav <路徑|home|pc|gallery|network>   view <ViewMode>   wait <frames>   settle（等 0.6 秒）   sleep <ms>
//!   move x,y   click x,y   rclick x,y   mclick x,y   dclick x,y   down x,y   up x,y   wheel x,y,dy
//!   ctrlclick x,y   shiftclick x,y
//!   key [Ctrl+][Shift+][Alt+]<egui 鍵名>   text <字串>   shot <檔案.png>   print（印出分頁狀態）
//!   idle <ms>（停止主動重繪，回報這段時間畫了幾個 frame；接近 0 才正常）
//!   spin <ms>（一直重畫，像捲動或拖曳時那樣，回報畫了幾個 frame 與每秒幾次）
//!   theme <light|dark>   extdrag x,y <檔案>（模擬從其他程式拖進來）   extdrop x,y <檔案>   extleave
//!   pick <Background|Video|Font|Theme|SaveTheme|Plugin|StartFolder> <檔案>（當成使用者在對話框選了它）
//!   hit x,y（印出系統認為那裡是視窗的哪個部位）   where（印出視窗位置）
//! 跑完自動結束；總時間上限 60 秒。

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Event, Key, Modifiers, MouseWheelUnit, PointerButton, Pos2, Vec2, ViewportCommand, pos2, vec2,
};

use crate::backend::{drop, window};
use crate::model::{Action, AppState, Location, ViewMode};

pub struct DevScript {
    pub size: Vec2,
    steps: VecDeque<Step>,
    started: Instant,
    sleep_until: Option<Instant>,
    shots_pending: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    mods: Modifiers,
    /// (結束時間, 已畫的 frame 數)
    idle: Option<(Instant, u32)>,
    /// (開始時間, 結束時間, 已畫的 frame 數)
    spin: Option<(Instant, Instant, u32)>,
}

enum Step {
    Ev(Vec<Event>, Modifiers),
    Act(Action),
    Sleep(u64),
    Shot(String),
    Print,
    Idle(u64),
    Spin(u64),
    Theme(bool),
    Ext(Option<drop::Drag>),
    Hit(i32, i32),
    Where,
}

fn xy(s: &str) -> Pos2 {
    let v: Vec<f32> = s.split(',').map(|p| p.trim().parse().expect("座標格式 x,y")).collect();
    pos2(v[0], v[1])
}

impl DevScript {
    pub fn from_args(args: &[String]) -> Option<Self> {
        let get = |n: &str| args.iter().position(|a| a == n).and_then(|i| args.get(i + 1)).cloned();
        let script = get("--script")?;
        let size = get("--size")
            .and_then(|s| s.split_once('x').map(|(a, b)| vec2(a.parse().unwrap(), b.parse().unwrap())))
            .unwrap_or(vec2(1919.0, 1030.0));
        let mut steps = VecDeque::from([Step::Sleep(300)]);
        for cmd in script.split(';').map(str::trim).filter(|c| !c.is_empty()) {
            let (op, arg) = cmd.split_once(' ').unwrap_or((cmd, ""));
            Self::parse(op, arg.trim(), &mut steps);
        }
        Some(DevScript {
            size,
            steps,
            started: Instant::now(),
            sleep_until: None,
            shots_pending: Default::default(),
            mods: Modifiers::NONE,
            idle: None,
            spin: None,
        })
    }

    fn parse(op: &str, arg: &str, out: &mut VecDeque<Step>) {
        let none = Modifiers::NONE;
        let btn = |p: Pos2, b: PointerButton, d: bool, m: Modifiers| {
            Step::Ev(vec![Event::PointerButton { pos: p, button: b, pressed: d, modifiers: m }], m)
        };
        let mut click = |p: Pos2, b: PointerButton, n: usize, m: Modifiers| {
            out.push_back(Step::Ev(vec![Event::PointerMoved(p)], m));
            out.push_back(Step::Ev(vec![], m));
            for _ in 0..n {
                out.push_back(btn(p, b, true, m));
                out.push_back(btn(p, b, false, m));
            }
            out.push_back(Step::Ev(vec![], none));
        };
        match op {
            "click" => click(xy(arg), PointerButton::Primary, 1, none),
            "ctrlclick" => click(xy(arg), PointerButton::Primary, 1, Modifiers::COMMAND | Modifiers::CTRL),
            "shiftclick" => click(xy(arg), PointerButton::Primary, 1, Modifiers::SHIFT),
            "dclick" => click(xy(arg), PointerButton::Primary, 2, none),
            "rclick" => click(xy(arg), PointerButton::Secondary, 1, none),
            "mclick" => click(xy(arg), PointerButton::Middle, 1, none),
            "move" => {
                out.push_back(Step::Ev(vec![Event::PointerMoved(xy(arg))], none));
                out.push_back(Step::Ev(vec![], none));
            }
            "down" => {
                out.push_back(Step::Ev(vec![Event::PointerMoved(xy(arg))], none));
                out.push_back(btn(xy(arg), PointerButton::Primary, true, none));
            }
            "up" => {
                out.push_back(Step::Ev(vec![Event::PointerMoved(xy(arg))], none));
                out.push_back(btn(xy(arg), PointerButton::Primary, false, none));
            }
            "wheel" => {
                let v: Vec<f32> = arg.split(',').map(|p| p.trim().parse().unwrap()).collect();
                out.push_back(Step::Ev(vec![Event::PointerMoved(pos2(v[0], v[1]))], none));
                out.push_back(Step::Ev(
                    vec![Event::MouseWheel {
                        unit: MouseWheelUnit::Point,
                        delta: vec2(0.0, v[2]),
                        phase: egui::TouchPhase::Move,
                        source: egui::MouseWheelSource::Trackpad,
                        modifiers: none,
                    }],
                    none,
                ));
                out.push_back(Step::Sleep(250));
            }
            "key" => {
                let mut m = none;
                let mut key = None;
                for part in arg.split('+') {
                    match part {
                        "Ctrl" => m = m | Modifiers::COMMAND | Modifiers::CTRL,
                        "Shift" => m = m | Modifiers::SHIFT,
                        "Alt" => m = m | Modifiers::ALT,
                        k => key = Key::from_name(k),
                    }
                }
                let key = key.unwrap_or_else(|| panic!("不認得的鍵：{arg}"));
                for pressed in [true, false] {
                    out.push_back(Step::Ev(
                        vec![Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: m }],
                        m,
                    ));
                }
                out.push_back(Step::Ev(vec![], none));
            }
            "text" => out.push_back(Step::Ev(vec![Event::Text(arg.into())], none)),
            "wait" => (0..arg.parse().unwrap_or(1)).for_each(|_| out.push_back(Step::Ev(vec![], none))),
            "settle" => out.push_back(Step::Sleep(600)),
            "sleep" => out.push_back(Step::Sleep(arg.parse().unwrap())),
            "shot" => out.push_back(Step::Shot(arg.into())),
            "idle" => out.push_back(Step::Idle(arg.parse().unwrap())),
            "spin" => out.push_back(Step::Spin(arg.parse().unwrap())),
            "theme" => out.push_back(Step::Theme(arg == "light")),
            "hit" => out.push_back(Step::Hit(xy(arg).x as i32, xy(arg).y as i32)),
            "where" => out.push_back(Step::Where),
            "extleave" => out.push_back(Step::Ext(None)),
            "extdrag" | "extdrop" => {
                let (at, file) = arg.split_once(' ').expect("extdrag x,y <檔案>");
                let pos = (xy(at).x as i32, xy(at).y as i32);
                let d = drop::Drag { paths: vec![file.into()], pos, ctrl: false, shift: false, dropped: op == "extdrop" };
                out.push_back(Step::Ext(Some(d)));
                out.push_back(Step::Sleep(150));
            }
            // pick <哪一種> <檔案>：不開系統對話框，直接當成使用者選好了
            "pick" => {
                let (what, file) = arg.split_once(' ').expect("pick <哪一種> <檔案>");
                use crate::backend::dialog::Pick::*;
                let what = [Background, Video, Font, Theme, SaveTheme, Plugin, StartFolder, AddonFolder].into_iter().find(|p| format!("{p:?}") == what);
                out.push_back(Step::Act(Action::Picked(what.expect("Pick"), file.into())));
            }
            "print" => out.push_back(Step::Print),
            "nav" => out.push_back(Step::Act(Action::Navigate(match arg {
                "home" => Location::Home,
                "pc" => Location::ThisPc,
                "gallery" => Location::Gallery,
                "network" => Location::Network,
                p => Location::Path(p.into()),
            }))),
            "view" => out.push_back(Step::Act(Action::SetView(
                ViewMode::ALL.into_iter().find(|v| format!("{v:?}") == arg).expect("ViewMode"),
            ))),
            _ => panic!("不認得的指令：{op}"),
        }
    }

    /// raw_input_hook：丟掉真實輸入，換成腳本的合成輸入。
    pub fn feed(&mut self, raw: &mut egui::RawInput) {
        raw.events.clear();
        raw.focused = true;
        if self.sleep_until.is_none()
            && let Some(Step::Ev(..)) = self.steps.front()
            && let Some(Step::Ev(ev, m)) = self.steps.pop_front()
        {
            if m != self.mods {
                raw.events.push(Event::ModifiersChanged(m));
                self.mods = m;
            }
            raw.events.extend(ev);
        }
    }

    /// 在 UI 之前處理非輸入步驟。
    pub fn step(&mut self, ctx: &egui::Context, st: &AppState, out: &mut Vec<Action>) {
        use std::sync::atomic::Ordering::SeqCst;
        if let Some((end, frames)) = &mut self.idle {
            let left = end.saturating_duration_since(Instant::now());
            if !left.is_zero() {
                *frames += 1;
                for c in ctx.repaint_causes() {
                    println!("  repaint: {c}");
                }
                ctx.request_repaint_after(left);
                return;
            }
            println!("idle frames={frames}");
            self.idle = None;
        }
        if let Some((from, end, frames)) = &mut self.spin {
            if Instant::now() < *end {
                *frames += 1;
                ctx.request_repaint();
                return;
            }
            println!("spin frames={frames} fps={:.1}", f64::from(*frames) / from.elapsed().as_secs_f64());
            self.spin = None;
        }
        ctx.request_repaint();
        if self.started.elapsed() > Duration::from_secs(60) {
            eprintln!("dev script 逾時");
            std::process::exit(2);
        }
        if let Some(t) = self.sleep_until {
            if Instant::now() < t {
                return;
            }
            self.sleep_until = None;
        }
        match self.steps.front() {
            Some(Step::Ev(..)) => {}
            None => {
                if self.shots_pending.load(SeqCst) == 0 {
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
            Some(_) => match self.steps.pop_front().unwrap() {
                Step::Act(a) => out.push(a),
                Step::Sleep(ms) => self.sleep_until = Some(Instant::now() + Duration::from_millis(ms)),
                Step::Shot(file) => {
                    let pending = self.shots_pending.clone();
                    pending.fetch_add(1, SeqCst);
                    ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |img| {
                        save_png(&file, &img);
                        println!("shot {file} {}x{}", img.resolution()[0], img.resolution()[1]);
                        pending.fetch_sub(1, SeqCst);
                    })));
                    self.sleep_until = Some(Instant::now() + Duration::from_millis(60));
                }
                Step::Theme(light) => crate::app::restyle(ctx, st.hwnd, &st.settings.look, light),
                Step::Ext(d) => drop::simulate(d),
                Step::Hit(x, y) => println!("hit {x},{y} = {}", window::hit_test(st.hwnd, x, y)),
                Step::Where => println!("where {:?}", window::placement(st.hwnd)),
                Step::Idle(ms) => self.idle = Some((Instant::now() + Duration::from_millis(ms), 0)),
                Step::Spin(ms) => self.spin = Some((Instant::now(), Instant::now() + Duration::from_millis(ms), 0)),
                Step::Print => {
                    let t = st.tab();
                    println!(
                        "preview={} tool={} shelf={} tab={}/{} loc={:?} visible={} selected={:?} view={:?} sort={:?}/{} group={:?} search={:?} rename={:?} menu={} loading={} error={:?} toasts={:?}",
                        st.preview.is_some(),
                        st.tool.is_some(),
                        st.shelf.len(),
                        st.active,
                        st.tabs.len(),
                        t.location,
                        t.visible.len(),
                        t.selected_paths(),
                        t.view,
                        t.sort,
                        t.ascending,
                        t.group_by,
                        t.search_active,
                        t.rename,
                        st.context_menu.is_some(),
                        t.loading,
                        t.error,
                        st.toasts.iter().map(|t| &t.text).collect::<Vec<_>>()
                    );
                }
                Step::Ev(..) => unreachable!(),
            },
        }
    }
}

fn save_png(file: &str, img: &egui::ColorImage) {
    let f = std::io::BufWriter::new(std::fs::File::create(file).expect("無法建立 PNG"));
    let mut enc = png::Encoder::new(f, img.resolution()[0] as u32, img.resolution()[1] as u32);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    let data: Vec<u8> = img.pixels().iter().flat_map(|c| [c.r(), c.g(), c.b()]).collect();
    enc.write_header().unwrap().write_image_data(&data).unwrap();
}
