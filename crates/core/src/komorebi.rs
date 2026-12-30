//! What the tiling window manager komorebi says about its workspaces, and what can be asked of it. It has some for each screen,
//! hides the windows of those that are not shown, and tells whoever subscribes about every change, with all it knows.
use serde::Deserialize;
use serde_json::json;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Workspace {
    /// The one it was given, or nothing.
    pub name: String,
    pub windows: Vec<isize>,
    /// Windows that lie on top of each other in one tile, from the first to the last, and which of them is seen.
    pub stacks: Vec<(Vec<isize>, usize)>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Screen {
    /// The same number Windows has for it.
    pub id: isize,
    pub shown: usize,
    pub workspaces: Vec<Workspace>,
}
/// Nothing at all while it does not run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Komorebi {
    pub screens: Vec<Screen>,
    /// It takes no commands then.
    pub paused: bool,
}
/// Where a window is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub screen: usize,
    pub workspace: usize,
    /// Is that workspace the one its screen shows?
    pub shown: bool,
    /// If another one lies on top of it: that one, and its own number in the stack.
    pub below: Option<(isize, usize)>,
}

impl Komorebi {
    pub fn screen(&self, id: isize) -> Option<&Screen> {
        self.screens.iter().find(|s| s.id == id)
    }
    pub fn has(&self, window: isize) -> bool {
        self.screens.iter().flat_map(|s| &s.workspaces).any(|w| w.windows.contains(&window))
    }
    pub fn place(&self, window: isize) -> Option<Place> {
        self.screens.iter().enumerate().find_map(|(screen, s)| {
            let workspace = s.workspaces.iter().position(|w| w.windows.contains(&window))?;
            let below = s.workspaces[workspace].stacks.iter().find_map(|(all, top)| {
                let n = all.iter().position(|w| *w == window)?;
                (n != *top).then(|| all.get(*top).map(|t| (*t, n)))?
            });
            Some(Place { screen, workspace, shown: workspace == s.shown, below })
        })
    }
    /// The workspace so many further on that screen, but not past the last or the first one. `None` if it is shown already.
    pub fn next(&self, screen: isize, by: isize) -> Option<usize> {
        let s = self.screen(screen)?;
        let last = s.workspaces.len().checked_sub(1)?;
        let to = s.shown.saturating_add_signed(by).min(last);
        (to != s.shown).then_some(to)
    }
}

/// Commands, each a line for its socket.
pub fn subscribe(pipe: &str) -> String {
    json!({ "type": "AddSubscriberPipe", "content": pipe }).to_string()
}
pub fn show(screen: usize, workspace: usize) -> String {
    json!({ "type": "FocusMonitorWorkspaceNumber", "content": [screen, workspace] }).to_string()
}
/// Bring up that window of the stack that is in use.
pub fn unstack(n: usize) -> String {
    json!({ "type": "FocusStackWindow", "content": n }).to_string()
}

/// A list of which one is in use. Some were plain lists in earlier versions.
#[derive(Deserialize)]
#[serde(untagged)]
enum Ring<T> {
    Ring {
        elements: Vec<T>,
        #[serde(default)]
        focused: usize,
    },
    List(Vec<T>),
}
impl<T> Default for Ring<T> {
    fn default() -> Self {
        Ring::List(vec![])
    }
}
impl<T> Ring<T> {
    fn open(self) -> (Vec<T>, usize) {
        match self {
            Ring::Ring { elements, focused } => (elements, focused),
            Ring::List(l) => (l, 0),
        }
    }
}
#[derive(Deserialize)]
struct Told {
    state: State,
}
#[derive(Deserialize)]
struct State {
    monitors: Ring<Monitor>,
    #[serde(default)]
    is_paused: bool,
}
#[derive(Deserialize)]
struct Monitor {
    id: isize,
    workspaces: Ring<Space>,
}
#[derive(Deserialize)]
struct Space {
    name: Option<String>,
    #[serde(default)]
    containers: Ring<Container>,
    monocle_container: Option<Container>,
    maximized_window: Option<Window>,
    #[serde(default)]
    floating_windows: Ring<Window>,
}
#[derive(Deserialize)]
struct Container {
    windows: Ring<Window>,
}
#[derive(Deserialize)]
struct Window {
    hwnd: isize,
}

/// One line of what it tells its subscribers. `None` if it is something else.
pub fn read(line: &str) -> Option<Komorebi> {
    let state = serde_json::from_str::<Told>(line).ok()?.state;
    let workspace = |s: Space| {
        let mut w = Workspace { name: s.name.unwrap_or_default().trim().into(), ..Default::default() };
        for c in s.containers.open().0.into_iter().chain(s.monocle_container) {
            let (all, top) = c.windows.open();
            let all: Vec<isize> = all.into_iter().map(|w| w.hwnd).collect();
            w.windows.extend(&all);
            if all.len() > 1 {
                w.stacks.push((all, top));
            }
        }
        w.windows.extend(s.floating_windows.open().0.into_iter().chain(s.maximized_window).map(|w| w.hwnd));
        w
    };
    let screen = |m: Monitor| {
        let (all, shown) = m.workspaces.open();
        Screen { id: m.id, shown, workspaces: all.into_iter().map(workspace).collect() }
    };
    Some(Komorebi { screens: state.monitors.open().0.into_iter().map(screen).collect(), paused: state.is_paused })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(h: isize) -> serde_json::Value {
        json!({ "hwnd": h, "title": "Ä \"quoted\" title", "exe": "a.exe", "class": "A", "rect": { "left": 0, "top": 0, "right": 9, "bottom": 9 } })
    }
    fn container(all: &[isize], focused: usize) -> serde_json::Value {
        json!({ "id": "x", "locked": false, "windows": { "elements": all.iter().map(|h| window(*h)).collect::<Vec<_>>(), "focused": focused } })
    }
    fn space(name: Option<&str>, containers: Vec<serde_json::Value>) -> serde_json::Value {
        json!({ "name": name, "containers": { "elements": containers, "focused": 0 }, "monocle_container": null, "maximized_window": null,
            "floating_windows": { "elements": [], "focused": 0 }, "layout": { "Default": "BSP" }, "tile": true })
    }
    /// As version 0.1.41 writes it, without most of what is not looked at.
    fn told() -> serde_json::Value {
        let mut last = space(None, vec![]);
        last["floating_windows"]["elements"] = json!([window(5)]);
        last["maximized_window"] = window(6);
        last["monocle_container"] = container(&[7], 0);
        let first = json!({ "id": 65537, "name": "DISPLAY1", "size": {}, "workspaces": { "focused": 1, "elements": [
            space(Some("web"), vec![container(&[1], 0), container(&[2, 3], 1)]), space(None, vec![container(&[4], 0)]), last ] } });
        let second = json!({ "id": 65539, "name": "DISPLAY2", "workspaces": { "focused": 0, "elements": [space(None, vec![])] } });
        json!({ "event": { "type": "FocusWorkspaceNumber", "content": 1 },
            "state": { "monitors": { "elements": [first, second], "focused": 0 }, "is_paused": false, "resize_delta": 50 } })
    }

    #[test]
    fn workspaces_as_komorebi_tells_them() {
        let k = read(&told().to_string()).unwrap();
        assert_eq!(k.screens.iter().map(|s| (s.id, s.shown, s.workspaces.len())).collect::<Vec<_>>(), [(65537, 1, 3), (65539, 0, 1)]);
        let w = &k.screens[0].workspaces;
        assert_eq!((w[0].name.as_str(), w[1].name.as_str()), ("web", ""));
        assert_eq!((&w[0].windows[..], &w[1].windows[..], &w[2].windows[..]), (&[1, 2, 3][..], &[4][..], &[7, 5, 6][..]));
        assert!(!k.paused && k.has(6) && !k.has(8));
    }
    #[test]
    fn floating_windows_were_a_plain_list_once() {
        let mut t = told();
        t["state"]["monitors"]["elements"][0]["workspaces"]["elements"][2]["floating_windows"] = json!([window(9)]);
        assert!(read(&t.to_string()).unwrap().has(9));
    }
    #[test]
    fn what_is_no_state_is_left_alone() {
        for t in ["", "{", "{}", "[1]", r#"{"event":{},"state":{}}"#] {
            assert_eq!(read(t), None, "{t}");
        }
    }
    #[test]
    fn a_window_is_found_on_its_workspace_and_in_its_stack() {
        let k = read(&told().to_string()).unwrap();
        let at = |workspace, shown, below| Some(Place { screen: 0, workspace, shown, below });
        assert_eq!(k.place(1), at(0, false, None));
        assert_eq!((k.place(2), k.place(3)), (at(0, false, Some((3, 0))), at(0, false, None)));
        assert_eq!((k.place(4), k.place(8)), (at(1, true, None), None));
    }
    #[test]
    fn the_wheel_stops_at_the_ends() {
        let k = read(&told().to_string()).unwrap();
        assert_eq!([-5, -1, 0, 1, 5].map(|by| k.next(65537, by)), [Some(0), Some(0), None, Some(2), Some(2)]);
        assert_eq!((k.next(65539, 1), k.next(1, 1)), (None, None));
        assert_eq!(Komorebi { screens: vec![Screen::default()], ..Default::default() }.next(0, 1), None);
    }
    #[test]
    fn commands_as_komorebi_reads_them() {
        let is = |t: String, like: serde_json::Value| assert_eq!(serde_json::from_str::<serde_json::Value>(&t).unwrap(), like);
        is(subscribe("smooth-1"), json!({ "type": "AddSubscriberPipe", "content": "smooth-1" }));
        is(show(1, 2), json!({ "type": "FocusMonitorWorkspaceNumber", "content": [1, 2] }));
        is(unstack(3), json!({ "type": "FocusStackWindow", "content": 3 }));
    }
}
