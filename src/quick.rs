use crate::{design as d, desktop, model::*, transfer::Progress};
use eframe::egui::{self, Frame, Margin, RichText, ScrollArea, ViewportCommand};
use fs2::FileExt;
use std::{
    fs,
    fs::OpenOptions,
    process::Command,
    thread,
    time::{Duration, Instant},
};

const PANEL_WIDTH: f32 = 312.0;
const PANEL_HEIGHT: f32 = 300.0;

pub fn launch(anchor: Option<(i32, i32)>) {
    if desktop::exit_requested() {
        return;
    }
    if desktop::instance_running("tray-panel.lock") {
        desktop::request_quick_close();
        return;
    }
    let _ = fs::remove_file(file("tray-panel-close"));
    if let Ok(exe) = std::env::current_exe() {
        let mut cmd = Command::new(exe);
        cmd.arg("tray-panel");
        if let Some((x, y)) = anchor {
            cmd.args([x.to_string(), y.to_string()]);
        }
        match cmd.spawn() {
            Ok(mut child) => {
                thread::spawn(move || {
                    let _ = child.wait();
                });
            }
            Err(e) => eprintln!("Quick panel: {e}"),
        }
    }
}

// Coordinates are only a positioning hint on X11. Wayland compositors own
// top-level window placement, so do not pretend to anchor a native popup there.
fn anchored_position(x: f32, y: f32, left: f32, top: f32, width: f32, height: f32) -> [f32; 2] {
    let gap = 12.0;
    let px = (x - PANEL_WIDTH / 2.0).clamp(left, (left + width - PANEL_WIDTH).max(left));
    let preferred = if y - PANEL_HEIGHT - gap >= top {
        y - PANEL_HEIGHT - gap
    } else {
        y + gap
    };
    let py = preferred.clamp(top, (top + height - PANEL_HEIGHT).max(top));
    [px, py]
}

fn x11_position() -> Option<[f32; 2]> {
    if std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_none() {
        return None;
    }
    let x = std::env::args().nth(2)?.parse::<i32>().ok()?;
    let y = std::env::args().nth(3)?.parse::<i32>().ok()?;
    // xrandr is optional; without geometry leave placement to the window manager.
    let result = Command::new("/usr/bin/xrandr")
        .arg("--listmonitors")
        .output()
        .ok()?;
    if !result.status.success() {
        return None;
    }
    for line in String::from_utf8_lossy(&result.stdout).lines().skip(1) {
        // Example: 1920/309x1080/174+0+0. Negative monitor offsets are supported.
        for token in line.split_whitespace() {
            let Some((w, rest)) = token.split_once('x') else {
                continue;
            };
            let Some((w, _)) = w.split_once('/') else {
                continue;
            };
            let Some((h, offsets)) = rest.split_once('/') else {
                continue;
            };
            let Some(first) = offsets.find(|c| c == '+' || c == '-') else {
                continue;
            };
            let offsets = &offsets[first..];
            let Some(second) = offsets[1..].find(|c| c == '+' || c == '-').map(|i| i + 1) else {
                continue;
            };
            let (Ok(w), Ok(h), Ok(left), Ok(top)) = (
                w.parse::<i32>(),
                h.parse::<i32>(),
                offsets[..second].parse::<i32>(),
                offsets[second..].parse::<i32>(),
            ) else {
                continue;
            };
            if w > 0
                && h > 0
                && x >= left
                && x < left.saturating_add(w)
                && y >= top
                && y < top.saturating_add(h)
            {
                return Some(anchored_position(
                    x as f32,
                    y as f32,
                    left as f32,
                    top as f32,
                    w as f32,
                    h as f32,
                ));
            }
        }
    }
    None
}

struct QuickPanel {
    state: State,
    progress: Progress,
    last_refresh: Instant,
    notice: String,
    had_focus: bool,
}
impl QuickPanel {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let prefs: d::Preferences = read("appearance.json");
        d::fonts(&cc.egui_ctx);
        d::apply(&cc.egui_ctx, &prefs);
        Self {
            state: read("state.json"),
            progress: read("transaction-progress.json"),
            last_refresh: Instant::now(),
            notice: String::new(),
            had_focus: false,
        }
    }
    fn count(&self) -> usize {
        self.state
            .sources
            .iter()
            .filter(|s| s.error.is_empty() && !s.name.to_lowercase().contains("github"))
            .map(|s| s.items.len())
            .sum()
    }
}
impl eframe::App for QuickPanel {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if desktop::quick_close_requested()
            || desktop::exit_requested()
            || ctx.input(|i| i.key_pressed(egui::Key::Escape))
        {
            ctx.send_viewport_cmd(ViewportCommand::Close);
            return;
        }
        let focused = ctx.input(|i| i.viewport().focused);
        if focused == Some(true) {
            self.had_focus = true;
        }
        if focused == Some(false) && self.had_focus {
            ctx.send_viewport_cmd(ViewportCommand::Close);
            return;
        }
        if self.last_refresh.elapsed() >= Duration::from_millis(350) {
            self.state = read("state.json");
            self.progress = read("transaction-progress.json");
            self.last_refresh = Instant::now();
            if self.state.busy {
                self.notice.clear();
            }
        }
        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(ctx.style().visuals.panel_fill)
                    .inner_margin(Margin::same(14)),
            )
            .show(ctx, |ui| {
                let p = d::palette(ui);
                ui.horizontal(|ui| {
                    d::icon(ui, d::Icon::Logo, p.accent);
                    ui.label(RichText::new("Aurora").size(17.0).strong());
                    d::right(ui, |ui| {
                        if ui.small_button("×").clicked() {
                            ctx.send_viewport_cmd(ViewportCommand::Close);
                        }
                    });
                });
                d::divider(ui);
                // Fixed bottom actions remain accessible even during long downloads.
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    if d::nav(
                        ui,
                        d::Icon::Close,
                        if self.state.busy {
                            "Exit after current operation"
                        } else {
                            "Exit Aurora"
                        },
                        false,
                        None,
                    ) {
                        desktop::request_exit();
                        ctx.send_viewport_cmd(ViewportCommand::Close);
                    }
                    let paused = desktop::paused();
                    if d::nav(
                        ui,
                        d::Icon::Clock,
                        if paused {
                            "Resume automatic updates"
                        } else {
                            "Pause automatic updates"
                        },
                        false,
                        None,
                    ) {
                        desktop::set_paused(!paused);
                    }
                    d::divider(ui);
                    ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                        ScrollArea::vertical()
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                if self.state.busy {
                                    self.progress.render(ui, &self.state, false, true);
                                } else {
                                    let count = self.count();
                                    ui.label(
                                        RichText::new(if self.state.checked_at.is_empty() {
                                            "Waiting for first check".into()
                                        } else {
                                            format!("{count} updates available")
                                        })
                                        .size(20.0)
                                        .strong(),
                                    );
                                    d::caption(
                                        ui,
                                        format!("Last check: {}", self.state.checked_at),
                                    );
                                    if d::action(
                                        ui,
                                        "Check for updates",
                                        true,
                                        desktop::operation_available(),
                                    )
                                    .clicked()
                                    {
                                        self.notice = match request("check") {
                                            Ok(()) => "Check queued".into(),
                                            Err(e) => e.to_string(),
                                        };
                                    }
                                }
                                let errors = self
                                    .state
                                    .sources
                                    .iter()
                                    .filter(|s| !s.error.is_empty())
                                    .count();
                                if errors > 0 {
                                    d::status(ui, &format!("{errors} source errors"), p.warning);
                                }
                                if !self.notice.is_empty() {
                                    d::caption(ui, &self.notice);
                                }
                                d::divider(ui);
                                for (page, label, icon) in [
                                    ("Overview", "Open Aurora", d::Icon::Overview),
                                    ("Activity", "Activity", d::Icon::History),
                                ] {
                                    if d::nav(ui, icon, label, false, None) {
                                        desktop::open_page(page);
                                        ctx.send_viewport_cmd(ViewportCommand::Close);
                                    }
                                }
                            });
                    });
                });
            });
        ctx.request_repaint_after(Duration::from_millis(150));
    }
}

// Native layer-shell backend. Kept in the executable to avoid a second installed
// file, version drift or an executable script loaded from the state directory.
const NATIVE_PANEL: &str = r####"import json
import math
import os
import sys
from pathlib import Path

WIDTH = 312
HEIGHT_HINT = 260

def placement(x, y, left, top, width, height):
    """One vertical and one horizontal anchor; margins in logical pixels."""
    if width <= 0 or height <= 0:
        return 'RIGHT', 'BOTTOM', 8, 8
    if x is None or y is None or not (left <= x < left + width and top <= y < top + height):
        return 'RIGHT', 'BOTTOM', 8, 8
    lx, ly = x-left, y-top
    distances = [ly, height-1-ly, lx, width-1-lx]
    edge = min(range(4), key=distances.__getitem__)
    def clamp(v, maxv): return max(0, min(int(v), max(0, maxv)))
    if edge < 2:
        return 'LEFT', ('TOP' if edge == 0 else 'BOTTOM'), clamp(lx-WIDTH/2, width-WIDTH), 8
    return ('LEFT' if edge == 2 else 'RIGHT'), 'TOP', 8, clamp(ly-HEIGHT_HINT/2, height-HEIGHT_HINT)

def summary(state, progress):
    busy = state.get('busy') is True
    valid = (busy and not progress.get('completed') and bool(progress.get('operation'))
             and progress.get('attempt') == state.get('last_attempt')
             and progress.get('operation') == state.get('status'))
    if not valid:
        return str(state.get('status') or 'Working'), '', None, '', ''
    phase = str(progress.get('phase') or state.get('status') or 'Working')
    package = str(progress.get('current_package') or '')
    base = str(progress.get('build_package') or '')
    if phase == 'Downloading sources' and base:
        package = base + (' · ' + package if package and package != base else '')
    active = progress.get('active') or {}
    single = next(iter(active.values())) if isinstance(active, dict) and len(active) == 1 else {}
    if not isinstance(single, dict): single = {}
    fraction = progress.get('fraction')
    if fraction is None: fraction = single.get('fraction')
    if not isinstance(fraction,(int,float)) or not math.isfinite(fraction) or not 0 <= fraction <= 1:
        fraction = None
    metrics, eta = '', ''
    if 'Downloading' in phase or phase == 'Synchronizing repositories':
        amount = progress.get('amount') or single.get('amount') or ''
        speed = progress.get('speed') or single.get('speed') or ''
        metrics = ' · '.join(str(v) for v in (amount,speed) if v)
        t = progress.get('eta') or single.get('eta') or ''
        if t and t != '--:--:--': eta = 'Download remaining: ' + str(t)
        if fraction is not None: phase += ' · ' + str(round(fraction*100)) + '% (reported)'
    elif phase == 'Installing packages':
        rate, remaining = progress.get('install_rate'), progress.get('install_eta')
        if isinstance(rate,(int,float)) and math.isfinite(rate) and rate>0 and isinstance(remaining,int) and remaining>=0:
            metrics = f'{rate*60:.1f} packages/min · step ETA {remaining//60}m {remaining%60:02d}s'
        if progress.get('total'): eta = f"Step: {progress.get('current',0)} / {progress['total']}"
        if fraction is not None: phase += ' · ' + str(round(fraction*100)) + '% (step)'
    return phase, package, fraction, metrics, eta

def self_test():
    import unittest
    class Regression(unittest.TestCase):
        def test_bottom(self): self.assertEqual(placement(1400,1070,0,0,1920,1080),('LEFT','BOTTOM',1244,8))
        def test_top(self): self.assertEqual(placement(100,5,0,0,1920,1080),('LEFT','TOP',0,8))
        def test_negative_monitor(self): self.assertEqual(placement(-1919,500,-1920,0,1920,1080),('LEFT','TOP',8,370))
        def test_unknown(self): self.assertEqual(placement(None,None,0,0,1920,1080),('RIGHT','BOTTOM',8,8))
        def test_small(self): self.assertEqual(placement(100,99,0,0,200,100),('LEFT','BOTTOM',0,8))
        def test_stale(self): self.assertEqual(summary({'busy':True,'status':'AUR','last_attempt':1},{'attempt':2,'operation':'AUR','phase':'old','fraction':1}),('AUR','',None,'',''))
        def test_download(self):
            v=summary({'busy':True,'status':'AUR','last_attempt':1},{'attempt':1,'operation':'AUR','phase':'Downloading sources','build_package':'burpsuite','current_package':'file.jar','fraction':0.11,'speed':'1.87M/s','amount':'84M / 748M','eta':'07:23'})
            self.assertEqual(v,('Downloading sources · 11% (reported)','burpsuite · file.jar',0.11,'84M / 748M · 1.87M/s','Download remaining: 07:23'))
        def test_idle_ignores_old(self): self.assertIsNone(summary({'busy':False},{'fraction':1})[2])
        def test_install(self):
            v=summary({'busy':True,'status':'AUR','last_attempt':1},{'attempt':1,'operation':'AUR','phase':'Installing packages','install_rate':.5,'install_eta':4,'current':2,'total':4})
            self.assertIn('30.0 packages/min',v[3]); self.assertEqual(v[4],'Step: 2 / 4')
    result=unittest.TextTestRunner(verbosity=2).run(unittest.defaultTestLoader.loadTestsFromTestCase(Regression))
    return 0 if result.wasSuccessful() else 1

if sys.argv[1:] == ['--self-test']:
    raise SystemExit(self_test())
try:
    import gi
    gi.require_version('Gtk','3.0')
    gi.require_version('GtkLayerShell','0.1')
    from gi.repository import Gtk, Gdk, GLib, Pango, GtkLayerShell as Layer
    initialized=Gtk.init_check([])
    if not (initialized[0] if isinstance(initialized,tuple) else initialized) or not Layer.is_supported():
        raise RuntimeError('layer-shell not supported')
except Exception as exc:
    print('Aurora native panel unavailable: '+str(exc), file=sys.stderr)
    raise SystemExit(78)
if sys.argv[1:] == ['--probe']:
    print('Native Wayland layer-shell available'); raise SystemExit(0)

state_dir = Path(sys.argv[1])
parent_pid = int(sys.argv[2])
try: x,y = int(sys.argv[3]),int(sys.argv[4])
except (IndexError,ValueError): x=y=None
if x == 0 and y == 0: x=y=None

def read(name):
    try:
        value=json.loads((state_dir/name).read_text())
        return value if isinstance(value,dict) else {}
    except (OSError,ValueError): return {}

def flag(name): return (state_dir/name).exists()

prefs=read('appearance.json')
light=prefs.get('theme')=='Light'
accent_list=['#7069cf','#4176d5','#228982','#676b78','#b24e7b']
idx=prefs.get('accent',0)
accent=accent_list[idx] if isinstance(idx,int) and 0<=idx<len(accent_list) else accent_list[0]
bg,fg,muted,border,hover=('#fbfbfc','#1e1e24','#676773','#dadAE1','#e8e8ee') if light else ('#18181b','#ededf1','#b7b7c2','#303036','#29292f')
if prefs.get('contrast'): border= '#898994' if light else '#5b5b67'
css=f'''
window {{ background-color: transparent; }}
#card {{ background-color: {bg}; color: {fg}; border: 1px solid {border}; border-radius: 12px; padding: 11px; }}
label {{ color: {fg}; font-size: 12px; }}
#title {{ font-weight: bold; font-size: 15px; }}
#phase {{ font-weight: bold; font-size: 13px; }}
#muted {{ color: {muted}; font-size: 11px; }}
button {{ color: {fg}; background: transparent; border: 0; border-radius: 6px; box-shadow: none; padding: 3px 8px; min-height: 20px; }}
button:hover {{ background: {hover}; }}
button:disabled label {{ color: {muted}; opacity: 0.6; }}
progressbar trough {{ min-height: 5px; background: {border}; border: none; border-radius: 3px; }}
progressbar progress {{ min-height: 5px; background: {accent}; border: none; border-radius: 3px; }}
separator {{ background-color: {border}; min-height: 1px; }}
'''
window=Gtk.Window(title='Aurora Quick Panel')
window.set_name('aurora-quick-native')
window.set_decorated(False)
window.set_resizable(False)
window.set_default_size(WIDTH,-1)
window.set_app_paintable(True)
visual=window.get_screen().get_rgba_visual()
if visual is not None: window.set_visual(visual)
provider=Gtk.CssProvider(); provider.load_from_data(css.encode())
Gtk.StyleContext.add_provider_for_screen(window.get_screen(),provider,Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION)
Layer.init_for_window(window)
Layer.set_layer(window,Layer.Layer.TOP)
Layer.set_exclusive_zone(window,0)
if hasattr(Layer,'set_keyboard_mode') and hasattr(Layer,'KeyboardMode') and hasattr(Layer.KeyboardMode,'ON_DEMAND'):
    Layer.set_keyboard_mode(window,Layer.KeyboardMode.ON_DEMAND)
display=Gdk.Display.get_default()
monitor=display.get_monitor_at_point(x,y) if x is not None else display.get_primary_monitor()
if monitor is None and display.get_n_monitors()>0: monitor=display.get_monitor(0)
if monitor is not None:
    Layer.set_monitor(window,monitor)
    g=monitor.get_geometry(); h,v,hm,vm=placement(x,y,g.x,g.y,g.width,g.height)
else: h,v,hm,vm='RIGHT','BOTTOM',8,8
for edge,margin in ((h,hm),(v,vm)):
    e=getattr(Layer.Edge,edge); Layer.set_anchor(window,e,True); Layer.set_margin(window,e,margin)

exit_code=0
had_focus=False
closed=False

def finish(code=0):
    global exit_code,closed
    if closed: return
    closed=True; exit_code=code
    if Gtk.main_level()>0: Gtk.main_quit()

def focus_in(*args):
    global had_focus
    had_focus=True; return False

def focus_out(*args):
    if had_focus: finish()
    return False

def keypress(widget,event):
    if event.keyval==Gdk.KEY_Escape: finish(); return True
    return False

window.connect('delete-event',lambda *_: (finish(),True)[1])
window.connect('focus-in-event',focus_in); window.connect('focus-out-event',focus_out)
window.connect('key-press-event',keypress)
card=Gtk.Box(orientation=Gtk.Orientation.VERTICAL,spacing=5); card.set_name('card'); card.set_size_request(WIDTH,-1); window.add(card)

def label(text='',name=None):
    l=Gtk.Label(label=text); l.set_xalign(0); l.set_ellipsize(Pango.EllipsizeMode.END); l.set_max_width_chars(32)
    if name: l.set_name(name)
    return l

def action(text, code):
    b=Gtk.Button(label=text); b.connect('clicked',lambda *_: finish(code)); return b

head=Gtk.Box(spacing=4); head.pack_start(label('◉  Aurora','title'),True,True,0); head.pack_end(action('×',0),False,False,0); card.pack_start(head,False,False,0)
card.pack_start(Gtk.Separator(),False,False,0)
phase=label('', 'phase'); package=label(); metrics=label('', 'muted'); eta=label('', 'muted'); bar=Gtk.ProgressBar()
for widget in (phase,package,bar,metrics,eta): card.pack_start(widget,False,False,0)
card.pack_start(Gtk.Separator(),False,False,0)
row=Gtk.Box(spacing=4); open_btn=action('Open Aurora',20); activity=action('Activity',21); row.pack_start(open_btn,True,True,0); row.pack_start(activity,True,True,0); card.pack_start(row,False,False,0)
check=action('Check for updates',23); card.pack_start(check,False,False,0)
pause=action('Pause automatic updates',24); card.pack_start(pause,False,False,0)
quit_btn=action('Exit Aurora',22); card.pack_start(quit_btn,False,False,0)

def text(widget,value):
    widget.set_text(value); widget.set_tooltip_text(value or None); widget.set_visible(bool(value))

last_visibility=None
def refresh():
    global last_visibility
    if os.getppid()!=parent_pid or flag('tray-panel-close') or flag('tray-exit'):
        finish(); return False
    state=read('state.json'); busy=state.get('busy') is True
    if busy:
        p, pkg, f, m, e=summary(state,read('transaction-progress.json'))
        resource=read('resource-status.json')
        stamp=resource.get('time')
        import time
        if (resource.get('active') is True and resource.get('attempt')==state.get('last_attempt') and isinstance(stamp,(float,int)) and -2<=time.time()-stamp<=15):
            mode=resource.get('profile')
            if mode in ('Eco','Balanced','Adaptive','Performance','Unrestricted'):
                m=(m+' · ' if m else '')+mode
        text(phase,p); text(package,pkg); text(metrics,m); text(eta,e)
        bar.set_visible(f is not None)
        if f is not None: bar.set_fraction(f)
    else:
        sources=state.get('sources') or []
        count=sum(len(s.get('items') or []) for s in sources if isinstance(s,dict) and not s.get('error') and 'github' not in str(s.get('name','')).lower())
        text(phase,f'{count} updates available' if state.get('checked_at') else 'Waiting for first check')
        text(package,''); text(metrics,'Last check: '+str(state['checked_at']) if state.get('checked_at') else ''); bar.hide()
        errors=sum(1 for s in sources if isinstance(s,dict) and s.get('error'))
        text(eta,f'{errors} source errors · see Activity' if errors else '')
    check.set_visible(not busy); check.set_sensitive(state.get('busy') is False)
    pause.set_label('Resume automatic updates' if flag('automation-paused') else 'Pause automatic updates')
    quit_btn.set_label('Exit after current operation' if busy else 'Exit Aurora')
    visible=tuple(w.get_visible() for w in (package,bar,metrics,eta,check))
    if visible != last_visibility:
        last_visibility=visible
        window.resize(WIDTH,1)
    return True

window.show_all()
if not closed and refresh():
    GLib.timeout_add(350,refresh); Gtk.main()
window.destroy()
raise SystemExit(exit_code)
"####;

fn run_wayland_panel() {
    let mut command = Command::new("/usr/bin/python3");
    command
        .env("GDK_BACKEND", "wayland")
        .arg("-c")
        .arg(NATIVE_PANEL)
        .arg(directory())
        .arg(std::process::id().to_string())
        .args(std::env::args().skip(2).take(2));
    let result = command.status();
    if desktop::exit_requested() || desktop::quick_close_requested() {
        return;
    }
    match result {
        Ok(status) => match status.code() {
            Some(0) => {}
            Some(20) => desktop::open_page("Overview"),
            Some(21) => desktop::open_page("Activity"),
            Some(22) => desktop::request_exit(),
            Some(23) => {
                if desktop::operation_available() {
                    let _ = request("check");
                }
            }
            Some(24) => desktop::set_paused(!desktop::paused()),
            _ => {
                eprintln!("Aurora Quick Panel unavailable: {status}; opening main window instead of an unanchored popup");
                desktop::open_page(if read::<State>("state.json").busy {
                    "Activity"
                } else {
                    "Overview"
                });
            }
        },
        Err(error) => {
            eprintln!("Aurora Quick Panel unavailable: {error}");
            desktop::open_page(if read::<State>("state.json").busy {
                "Activity"
            } else {
                "Overview"
            });
        }
    }
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    init()?;
    if desktop::exit_requested() {
        return Ok(());
    }
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(file("tray-panel.lock"))?;
    if FileExt::try_lock_exclusive(&lock).is_err() {
        return Ok(());
    }
    if desktop::exit_requested() {
        return Ok(());
    }
    if std::env::var_os("WAYLAND_DISPLAY").is_some()
        || std::env::var("XDG_SESSION_TYPE").as_deref() == Ok("wayland")
    {
        run_wayland_panel();
        let _ = fs::remove_file(file("tray-panel-close"));
        return Ok(());
    }
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Aurora Quick Panel")
        .with_app_id("aurora-updater-quick")
        .with_inner_size([PANEL_WIDTH, PANEL_HEIGHT])
        .with_resizable(false)
        .with_decorations(false)
        .with_icon(desktop::window_icon());
    if let Some(position) = x11_position() {
        viewport = viewport.with_position(egui::pos2(position[0], position[1]));
    }
    let options = eframe::NativeOptions {
        viewport,
        persist_window: false,
        ..Default::default()
    };
    let result = eframe::run_native(
        "Aurora Quick Panel",
        options,
        Box::new(|cc| Ok(Box::new(QuickPanel::new(cc)))),
    )
    .map_err(|e| std::io::Error::other(e.to_string()));
    let _ = fs::remove_file(file("tray-panel-close"));
    result?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn anchor_near_bottom_and_edges() {
        assert_eq!(
            anchored_position(1910.0, 1070.0, 0.0, 0.0, 1920.0, 1080.0),
            [1608.0, 758.0]
        );
        assert_eq!(
            anchored_position(-1910.0, 10.0, -1920.0, 0.0, 1920.0, 1080.0),
            [-1920.0, 22.0]
        );
    }
}
