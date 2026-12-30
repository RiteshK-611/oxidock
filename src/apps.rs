//! Builds the dock's app list on a background thread: the taskbar's apps in its order, then other running apps.
use crate::win::{self, Hwnd, Icon};
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use windows::Win32::Storage::EnhancedStorage::{PKEY_AppUserModel_ID, PKEY_FileDescription, PKEY_Link_TargetParsingPath};

const ICON_PX: i32 = 128; // the largest magnified icon is 48pt, 96px at 200% scaling

#[derive(Clone)]
pub struct App {
    pub key: String,
    pub name: String,
    pub launch: String,
    pub windows: Vec<Hwnd>, // z-order, topmost first
    pub icon: Option<Arc<Icon>>,
    pub badge: bool,
    /// App ID of its native taskbar button, for that button's right-click menu.
    pub button: Option<String>,
}

struct Info {
    name: String,
    launch: String,
    icon: Option<Arc<Icon>>,
    /// Lowercase app IDs / exe paths that identify this app's windows.
    ids: Vec<String>,
}

/// Name, icon and launch target for an app ID (looked up in the Start menu's AppsFolder) or exe path.
fn resolve(aumid: Option<&str>, exe: Option<&str>) -> Info {
    let apps_path = aumid.map(|id| format!("shell:AppsFolder\\{id}"));
    let from_apps = apps_path.as_deref().and_then(win::shell_item);
    let from_exe = exe.and_then(win::shell_item);
    let name = from_apps
        .as_ref()
        .and_then(win::item_name)
        .or_else(|| from_exe.as_ref().and_then(|i| win::item_string(i, &PKEY_FileDescription)))
        .or_else(|| exe.map(win::exe_stem))
        .unwrap_or_default();
    let icon = [&from_apps, &from_exe].into_iter().flatten().find_map(|i| win::item_icon(i, ICON_PX)).map(Arc::new);
    // Pinned desktop apps: the exe behind the app ID, so windows without an explicit ID still match.
    let target = from_apps.as_ref().and_then(|i| win::item_string(i, &PKEY_Link_TargetParsingPath));
    let launch = from_apps.is_some().then(|| apps_path.clone()).flatten().or(exe.map(String::from)).or(apps_path).unwrap_or_default();
    let ids = [aumid, target.as_deref()].into_iter().flatten().map(str::to_lowercase).collect();
    Info { name, launch, icon, ids }
}

fn app(key: &str, info: &Info) -> App {
    App { key: key.into(), name: info.name.clone(), launch: info.launch.clone(), windows: Vec::new(), icon: info.icon.clone(), badge: false, button: None }
}

/// The taskbar's own shortcut for a pinned app, which knows apps the Start menu may not (a pinned Chrome profile).
fn pinned_shortcut(id: &str) -> Option<String> {
    let dir = format!("{}\\Microsoft\\Internet Explorer\\Quick Launch\\User Pinned\\TaskBar", std::env::var("APPDATA").ok()?);
    std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path().to_string_lossy().into_owned()).find(|p| {
        let own = win::shell_item(p).and_then(|i| win::item_string(&i, &PKEY_AppUserModel_ID));
        own.is_some_and(|own| own.eq_ignore_ascii_case(id))
    })
}

/// Each taskbar's app buttons from its last good read, the primary taskbar first (`false` sorts first). Kept
/// apart, so one that can't be read (auto-hidden, full-screen, focused) keeps its apps while others still can.
type Buttons = BTreeMap<(bool, Hwnd), Vec<win::Button>>;

/// The buttons that decide which apps show and in what order: the primary taskbar's, once it has been read.
fn taskbar_order(buttons: &Buttons) -> &[win::Button] {
    buttons.values().next().map_or(&[], Vec::as_slice)
}

/// Is this the app's taskbar button? By app ID, else by name: an app can sit on the taskbar under an ID it set at
/// runtime (Webex), which nothing outside the process can map back to its exe.
fn is_button_of(b: &win::Button, ids: &[String], name: &str) -> bool {
    // Whatever follows the name (" - 1 running window pinned") is in the display language.
    ids.contains(&b.id.to_lowercase()) || b.name.strip_prefix(name).is_some_and(|rest| rest.is_empty() || rest.starts_with(" - "))
}

/// Latest snapshot from the background thread.
#[derive(Clone, Default)]
pub struct State {
    pub apps: Vec<App>,
    pub taskbars: Vec<win::Taskbar>,
}

/// Starts the refresher; read the latest snapshot from the returned mutex.
/// `spread_pt` is how far the magnified dock can grow past the native buttons on each side.
pub fn spawn(spread_pt: f32) -> Arc<Mutex<State>> {
    let shared = Arc::new(Mutex::new(State::default()));
    let out = shared.clone();
    std::thread::spawn(move || {
        win::com_init();
        let uia = win::uia();
        let mut known: HashMap<String, Info> = HashMap::new(); // taskbar and running apps resolved so far
        let mut seen: Vec<String> = Vec::new(); // first-seen order, for apps without a button to take their place from
        // Last good read per taskbar. Its UI Automation tree goes empty while it has focus (e.g. after Start
        // closes) and when hidden, so keep the last read for as long as that taskbar stays visible at the bottom.
        let mut last_bars: HashMap<win::Hwnd, win::Taskbar> = HashMap::new();
        let mut last_buttons = Buttons::new();
        loop {
            for (bar, buttons) in uia.as_ref().map(|u| win::read_taskbars(u, spread_pt)).unwrap_or_default() {
                let key = (!bar.primary, bar.hwnd);
                // A changed button (newly pinned, say) may now have a shortcut naming it: look failed IDs up again.
                if last_buttons.get(&key) != Some(&buttons) {
                    known.retain(|_, i| !i.name.is_empty());
                }
                last_buttons.insert(key, buttons);
                last_bars.insert(bar.hwnd, bar);
            }
            last_bars.retain(|&h, _| win::is_bottom_taskbar(h));
            last_buttons.retain(|&(_, h), _| win::exists(h));
            let taskbars = last_bars.values().cloned().collect();
            let order = taskbar_order(&last_buttons);
            let mut apps: Vec<App> = Vec::new();
            let mut ids: Vec<Vec<String>> = Vec::new();
            // Every taskbar button is a pinned or a running app, in any display language.
            for b in order {
                let info = known.entry(b.id.clone()).or_insert_with(|| {
                    let file = Path::new(&b.id).is_absolute().then(|| b.id.clone()).or_else(|| pinned_shortcut(&b.id));
                    resolve(Some(&b.id), file.as_deref())
                });
                // An ID that names nothing by itself (set at runtime) is left to its windows below.
                // Uncombined buttons repeat their app's ID.
                if !info.name.is_empty() && !apps.iter().any(|a| a.key == b.id) {
                    apps.push(app(&b.id, info));
                    ids.push(info.ids.clone());
                }
            }
            for w in win::app_windows() {
                // Match on the explicit app ID when there is one: UWP apps all share ApplicationFrameHost.exe.
                let Some(mut wid) = w.aumid.as_ref().or(w.exe.as_ref()).map(|s| s.to_lowercase()) else { continue };
                // Explorer windows carry no app ID, and the pinned Explorer targets a shell folder, not the exe.
                if wid.ends_with("\\explorer.exe") {
                    wid = "microsoft.windows.explorer".into();
                }
                let idx = match ids.iter().position(|ids| ids.contains(&wid)) {
                    Some(i) => i,
                    None => {
                        // An empty name is a button ID cached above, which the window's exe can still describe.
                        if known.get(&wid).is_none_or(|i| i.name.is_empty()) {
                            known.insert(wid.clone(), resolve(w.aumid.as_deref(), w.exe.as_deref()));
                        }
                        apps.push(app(&wid, &known[&wid]));
                        ids.push(vec![wid]);
                        apps.len() - 1
                    }
                };
                apps[idx].windows.push(w.hwnd);
            }
            let mut ranked: Vec<(usize, App)> = apps
                .into_iter()
                .zip(&ids)
                .map(|(mut a, ids)| {
                    let mine = |b: &&win::Button| is_button_of(b, ids, &a.name);
                    // Primary first, so a stale read of a hidden taskbar doesn't override a current one.
                    let badge = last_buttons.values().find_map(|bar| bar.iter().filter(mine).map(|b| b.badge).reduce(|x, y| x || y));
                    let button = last_buttons.values().flatten().find(mine).map(|b| b.id.clone());
                    let rank = order.iter().position(|b| mine(&b)).unwrap_or(usize::MAX);
                    (a.badge, a.button) = (badge.unwrap_or(false), button);
                    (rank, a)
                })
                .collect();
            for (_, a) in &ranked {
                if !seen.contains(&a.key) {
                    seen.push(a.key.clone());
                }
            }
            seen.retain(|k| ranked.iter().any(|(_, a)| &a.key == k));
            ranked.sort_by_key(|(rank, a)| (*rank, seen.iter().position(|k| k == &a.key)));
            let apps = ranked.into_iter().map(|(_, a)| a).collect();
            *out.lock().unwrap() = State { apps, taskbars };
            std::thread::sleep(Duration::from_millis(500));
        }
    });
    shared
}

#[cfg(test)]
mod tests {
    use super::*;

    fn button(id: &str, name: &str) -> win::Button {
        win::Button { id: id.into(), name: name.into(), badge: false }
    }

    #[test]
    fn reading_only_a_secondary_taskbar_keeps_the_primary_apps() {
        let mut buttons = Buttons::new();
        buttons.insert((false, 2), vec![button("pinned", "Pinned")]);
        buttons.insert((true, 1), vec![button("other", "Other")]);
        buttons.insert((true, 1), Vec::new());
        assert_eq!(taskbar_order(&buttons)[0].id, "pinned");
    }

    #[test]
    fn button_matches_in_any_language() {
        let b = button("Runtime.Id", "Webex - 1 aktives Fenster angeheftet");
        assert!(is_button_of(&b, &["runtime.id".into()], ""));
        assert!(is_button_of(&b, &[], "Webex"));
        assert!(!is_button_of(&b, &[], "Web"));
    }
}
