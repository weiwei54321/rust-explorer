//! 取代 Windows 檔案總管與自動啟動：設定裡的區塊與確認視窗。

use eframe::egui::{Context, Label, RichText, Ui, vec2};

use super::settings::{head, line, toggle};
use super::tools::{button, card, dim, text_width};
use crate::backend::startup::Startup;
use crate::backend::takeover::{Ask, Broken, Job, State, Takeover, risk};
use crate::model::*;
use crate::theme;

/// 資料夾
const GLYPH: &str = "\u{E8B7}";

/// 設定頁的區塊
pub fn section(ui: &mut Ui, t: &mut Takeover, out: &mut Vec<Action>) {
    head(ui, tr!("Windows 整合"));
    let (state, startup) = t.state();
    let about = match &state {
        State::Off => tr!("在其他地方開啟資料夾、磁碟機或按 Win+E 時，改用這個程式").to_owned(),
        State::On => tr!("已取代：開啟資料夾、磁碟機和按 Win+E 都會用這個程式").to_owned(),
        State::Partial => tr!("只有一部分還是用這個程式開啟，其他的已經被改過").to_owned(),
        State::Other(p) => trf!("目前是用另一個位置的程式開啟：{}", p.display()),
    };
    let set = match state {
        State::Off => Some(tr!("取代…")),
        State::On => None,
        State::Partial => Some(tr!("重新取代…")),
        State::Other(_) => Some(tr!("改用這個程式…")),
    };
    // 原本就沒取代時不必顯示還原
    let back = (state != State::Off).then(|| tr!("還原##檔案總管"));
    let (set, back) = if t.busy { (Some(tr!("處理中…")), None) } else { (set, back) };
    let w: f32 = [set, back].iter().flatten().map(|l| text_width(ui, l) + 28.0).sum();
    let w = if set.is_some() && back.is_some() { w + 8.0 } else { w };
    line(ui, tr!("取代檔案總管"), &about, w, |ui| {
        if set.is_some_and(|l| button(ui, l, false, !t.busy)) {
            out.push(Action::Takeover(Ask::Show));
        }
        if back.is_some_and(|l| button(ui, l, false, true)) {
            out.push(run(Some(false), None));
        }
    });

    let about = match &startup {
        Startup::Off | Startup::On => tr!("登入後最小化在工作列，不會跳到前面").to_owned(),
        Startup::Blocked => tr!("已在工作管理員停用；打開這裡就會恢復").to_owned(),
        Startup::Other(p) => trf!("目前啟動的是另一個位置的程式：{}；打開後改用這個程式", p.display()),
    };
    let now = startup == Startup::On;
    let mut on = now;
    toggle(ui, tr!("登入 Windows 時自動啟動"), &about, &mut on);
    if on != now && !t.busy {
        out.push(run(None, Some(on)));
    }
}

fn run(folders: Option<bool>, startup: Option<bool>) -> Action {
    Action::Takeover(Ask::Run(Job { folders, startup }))
}

pub struct View {
    /// 登錄指向的程式不見了；None 表示是從設定來的，關閉後要回去
    pub broken: Option<Broken>,
}

impl View {
    pub fn show(&mut self, ctx: &Context, st: &mut AppState, out: &mut Vec<Action>) {
        let broken = self.broken.clone().unwrap_or_default();
        let title = match (&broken.folders, &broken.startup) {
            (Some(_), _) => tr!("資料夾打不開了"),
            (None, Some(_)) => tr!("自動啟動失效了"),
            _ => tr!("取代 Windows 檔案總管？"),
        };
        let exe = st.takeover.exe().to_path_buf();
        card(ctx, GLYPH, title, vec2(540.0, 0.0), out, |ui, out| {
            if let Some(p) = &broken.folders {
                text(ui, &trf!("你之前用這個程式取代了 Windows 檔案總管，但是「{}」已經不在了，可能被搬走、改名或刪除，所以現在從其他地方開啟資料夾會失敗。", p.display()));
                text(ui, tr!("可以改用現在執行的這個，或還原成 Windows 檔案總管。"));
            } else if let Some(p) = &broken.startup {
                text(ui, &trf!("登入 Windows 時要啟動的「{}」已經不在了，可能被搬走、改名或刪除。", p.display()));
                text(ui, tr!("可以改用現在執行的這個，或關閉自動啟動。"));
            } else {
                part(ui, tr!("會改變"), &[
                    tr!("開啟資料夾和磁碟機，包括桌面上的資料夾，會用這個程式"),
                    tr!("按 Win+E 會開啟這個程式"),
                ]);
                part(ui, tr!("不會改變"), &[
                    tr!("桌面、工作列和開始功能表仍由 Windows 負責，工作列上的檔案總管圖示可能還是開原本的"),
                    tr!("控制台、資源回收筒、手機等特殊位置，以及程式直接呼叫檔案總管時，仍由 Windows 開啟"),
                    tr!("只影響目前的使用者，不需要系統管理員權限"),
                ]);
                part(ui, tr!("還原的方法"), &[
                    tr!("到設定的「進階」頁按「還原」，會放回原本的設定"),
                    tr!("搬移、改名或刪除程式之前要先還原，不然資料夾會打不開"),
                ]);
            }
            ui.add_space(6.0);
            dim(ui, tr!("程式的位置，之後請不要移動："));
            text(ui, &exe.display().to_string());
            if let Some(w) = risk(&exe) {
                ui.add_space(4.0);
                ui.add(Label::new(RichText::new(w).font(theme::bold(12.0)).color(theme::c().text)).wrap());
            }
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                // 兩項都失效時一起處理
                let job = |on: bool| match &self.broken {
                    Some(b) => run(b.folders.as_ref().map(|_| on), b.startup.as_ref().map(|_| on)),
                    None => run(Some(on), None),
                };
                let mut end = false;
                if button(ui, if self.broken.is_some() { tr!("改用現在這個") } else { tr!("取代") }, true, true) {
                    out.push(job(true));
                    end = true;
                }
                let undo = if broken.folders.is_some() { tr!("還原##檔案總管") } else { tr!("關閉自動啟動") };
                if self.broken.is_some() && button(ui, undo, false, true) {
                    out.push(job(false));
                    end = true;
                }
                end |= button(ui, tr!("取消"), false, true);
                if end {
                    out.push(if self.broken.is_none() { Action::OpenAdvanced } else { Action::CloseTool });
                }
            });
        });
    }
}

fn text(ui: &mut Ui, s: &str) {
    ui.add(Label::new(RichText::new(s).color(theme::c().text)).wrap());
}

fn part(ui: &mut Ui, title: &str, lines: &[&str]) {
    ui.add_space(4.0);
    ui.label(RichText::new(title).font(theme::bold(12.0)));
    for l in lines {
        text(ui, &format!("•  {l}"));
    }
}
