//! `<Overlay closing>` and Rust `Overlay::closing`: while an overlay is
//! closing (staying mounted for an exit animation), `onCancel` (Escape and
//! back) and `onPressOutside` yield to what is under it, and toggling
//! `closing` back to `false` restores both cleanly without remounting.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use crossbeam_channel::Receiver;
use nsh_core::{
    ApproxTextEngine, EventKind, EventMask, EventPayload, MountBatch, MountItem, NodeId,
    PayloadValue, Point, Points, ROOT_ID, Size, TouchEvent, TouchPhase, TouchPoint,
    element::Root,
    keymap::{KeyMatch, Keymap, Keystroke},
    platform::Os,
    prelude::*,
};
use nsh_engine::{App, Bundle, Engine, EngineConfig, Environment};
use rustc_hash::FxHashMap;

use crate::{ChannelSink, temporary_root};

fn engine_config(app: App) -> EngineConfig {
    EngineConfig {
        app,
        viewport: Size::new(px(400.0), px(300.0)),
        trace: false,
        content_culling: false,
        network: None,
        websocket: None,
        refuse_connections: None,
        filesystem: None,
        assets: None,
        environment: Environment {
            os: Os::Android,
            ..Environment::default()
        },
        header_heights: (Points(44.0), Points(96.0)),
        limits: nsh_engine::Limits::default(),
        ui_sets: Vec::new(),
        runtime: None,
        support_dir: None,
        cache: nsh_engine::CacheOptions::off(),
        storage: None,
        clock: Default::default(),
        context: Default::default(),
        pinned: Default::default(),
        clipboard: None,
        host: Default::default(),
        picker: None,
        audio: None,
        windows: None,
        login_item: None,
        data_dir: None,
    }
}

#[derive(Default)]
struct State {
    ids: FxHashMap<String, NodeId>,
    texts: FxHashMap<NodeId, String>,
    events: FxHashMap<NodeId, EventMask>,
    keymap: Option<Arc<Keymap>>,
}

impl State {
    fn apply(&mut self, batch: MountBatch) {
        for item in batch.items {
            match item {
                MountItem::ViewProps { id, props } => {
                    if let Some(test_id) = props.test_id.as_deref() {
                        self.ids.insert(test_id.to_owned(), id);
                    }
                }
                MountItem::Text { id, text, .. } => {
                    self.texts.insert(id, text.text.to_string());
                }
                MountItem::Remove { id, .. } => {
                    self.texts.remove(&id);
                    self.events.remove(&id);
                }
                MountItem::Events { id, events } => {
                    self.events.insert(id, events);
                }
                MountItem::Keymap(keymap) => {
                    self.keymap = Some(keymap);
                }
                _ => {}
            }
        }
    }

    fn wait_until(&mut self, rx: &Receiver<MountBatch>, mut pred: impl FnMut(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !pred(self) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let batch = rx.recv_timeout(remaining).unwrap_or_else(|_| {
                panic!(
                    "timed out; texts={:?} ids={:?} events={:?} keymap={:?}",
                    self.texts, self.ids, self.events, self.keymap
                )
            });
            self.apply(batch);
        }
        while let Ok(batch) = rx.recv_timeout(Duration::from_millis(20)) {
            self.apply(batch);
        }
    }

    fn shows(&self, needle: &str) -> bool {
        self.texts.values().any(|t| t == needle)
    }

    fn text_starting(&self, prefix: &str) -> Option<&str> {
        self.texts
            .values()
            .find(|t| t.starts_with(prefix))
            .map(String::as_str)
    }

    fn listens(&self, id: NodeId, event: EventKind) -> bool {
        self.events.get(&id).is_some_and(|e| e.contains(event))
    }

    fn escape_binding(&self) -> Option<u32> {
        let keymap = self.keymap.as_ref()?;
        let escape = Keystroke::parse("escape", Os::Android).unwrap();
        match keymap.find_in(ROOT_ID, escape, false, false) {
            KeyMatch::Fire(id) => Some(id),
            _ => None,
        }
    }
}

fn press(engine: &Engine, id: NodeId) {
    engine
        .control()
        .dispatch_event(id, EventKind::Press, EventPayload::None);
}

fn press_escape(engine: &Engine, state: &State) {
    let binding = state
        .escape_binding()
        .expect("escape should be bound by an active overlay");
    engine.control().dispatch_event(
        ROOT_ID,
        EventKind::KeyCommand,
        EventPayload::Value(PayloadValue::Number(binding as f64)),
    );
}

fn press_back(engine: &Engine) {
    engine
        .control()
        .dispatch_event(ROOT_ID, EventKind::BackPress, EventPayload::None);
}

fn touch_outside(engine: &Engine, outside: NodeId) {
    let touch = EventPayload::Touch(Box::new(TouchEvent {
        phase: TouchPhase::Start,
        timestamp: 0.0,
        modifiers: Default::default(),
        activated: None,
        points: vec![TouchPoint {
            id: 1,
            target: outside,
            path: vec![outside, ROOT_ID],
            page: point(px(10.0), px(10.0)),
            location: point(px(10.0), px(10.0)),
            changed: true,
            pointer_type: nsh_core::PointerType::Touch,
            pressure: 0.5,
            tilt_x: 0.0,
            tilt_y: 0.0,
            coalesced: Vec::new(),
            eraser: false,
            barrel: false,
        }],
    }));
    engine
        .control()
        .dispatch_event(ROOT_ID, EventKind::Touch, touch);
}

fn assert_closing_lifecycle(engine: &Engine, rx: &Receiver<MountBatch>) {
    let mut state = State::default();
    state.wait_until(rx, |s| {
        s.shows("OuterBody")
            && s.shows("InnerBody")
            && s.ids.contains_key("outer")
            && s.ids.contains_key("inner")
            && s.ids.contains_key("outside")
            && s.ids.contains_key("toggle-inner")
            && s.ids.contains_key("toggle-outer")
            && s.ids.contains_key("probe")
            && s.escape_binding().is_some()
    });
    let outer = state.ids["outer"];
    let inner = state.ids["inner"];
    let outside = state.ids["outside"];
    let toggle_inner = state.ids["toggle-inner"];
    let toggle_outer = state.ids["toggle-outer"];
    let probe = state.ids["probe"];

    assert!(state.listens(outer, EventKind::PressOutside));
    assert!(state.listens(inner, EventKind::PressOutside));
    assert!(state.listens(ROOT_ID, EventKind::BackPress));

    // Both open (`outer` omitted `closing`, `inner` starts `false`): Escape and
    // back hit `inner`, and a press outside hits both overlays.
    press_escape(engine, &state);
    state.wait_until(rx, |s| s.text_starting("log:") == Some("log:inner-cancel"));
    press_back(engine);
    state.wait_until(rx, |s| {
        s.text_starting("log:") == Some("log:inner-cancel,inner-cancel")
    });
    touch_outside(engine, outside);
    state.wait_until(rx, |s| {
        s.text_starting("log:") == Some("log:inner-cancel,inner-cancel,outer-outside,inner-outside")
    });

    // Mark `inner` closing while keeping it mounted: Escape, back, and outside
    // presses skip `inner` and go to `outer`.
    press(engine, toggle_inner);
    state.wait_until(rx, |s| {
        s.text_starting("state:") == Some("state:outer=false,inner=true")
            && !s.listens(inner, EventKind::PressOutside)
    });
    assert!(state.shows("InnerBody"), "closing overlay stays mounted");
    assert!(state.listens(outer, EventKind::PressOutside));
    assert!(state.escape_binding().is_some());

    press_escape(engine, &state);
    state.wait_until(rx, |s| {
        s.text_starting("log:")
            == Some("log:inner-cancel,inner-cancel,outer-outside,inner-outside,outer-cancel")
    });
    press_back(engine);
    state.wait_until(rx, |s| {
        s.text_starting("log:")
            == Some(
                "log:inner-cancel,inner-cancel,outer-outside,inner-outside,outer-cancel,outer-cancel",
            )
    });
    touch_outside(engine, outside);
    state.wait_until(rx, |s| {
        s.text_starting("log:")
            == Some(
                "log:inner-cancel,inner-cancel,outer-outside,inner-outside,outer-cancel,outer-cancel,outer-outside",
            )
    });

    // Mark `outer` closing too: both stay mounted, Escape binding and root
    // BackPress/PressOutside drop, and neither overlay hears back or touches.
    press(engine, toggle_outer);
    state.wait_until(rx, |s| {
        s.text_starting("state:") == Some("state:outer=true,inner=true")
            && s.escape_binding().is_none()
            && !s.listens(ROOT_ID, EventKind::BackPress)
            && !s.listens(ROOT_ID, EventKind::PressOutside)
            && !s.listens(outer, EventKind::PressOutside)
    });
    assert!(state.shows("OuterBody") && state.shows("InnerBody"));

    press_back(engine);
    touch_outside(engine, outside);
    press(engine, probe);
    state.wait_until(rx, |s| s.text_starting("probes:") == Some("probes:1"));
    assert_eq!(
        state.text_starting("log:"),
        Some(
            "log:inner-cancel,inner-cancel,outer-outside,inner-outside,outer-cancel,outer-cancel,outer-outside"
        ),
        "neither closing overlay should fire cancel or press-outside"
    );

    // Rapid reopen (`inner`: closing true -> false) restores both Escape/back
    // and outside-press interception cleanly while `outer` remains closing.
    press(engine, toggle_inner);
    state.wait_until(rx, |s| {
        s.text_starting("state:") == Some("state:outer=true,inner=false")
            && s.escape_binding().is_some()
            && s.listens(inner, EventKind::PressOutside)
            && s.listens(ROOT_ID, EventKind::BackPress)
            && s.listens(ROOT_ID, EventKind::PressOutside)
    });

    press_escape(engine, &state);
    state.wait_until(rx, |s| {
        s.text_starting("log:")
            == Some(
                "log:inner-cancel,inner-cancel,outer-outside,inner-outside,outer-cancel,outer-cancel,outer-outside,inner-cancel",
            )
    });
    press_back(engine);
    state.wait_until(rx, |s| {
        s.text_starting("log:")
            == Some(
                "log:inner-cancel,inner-cancel,outer-outside,inner-outside,outer-cancel,outer-cancel,outer-outside,inner-cancel,inner-cancel",
            )
    });
    touch_outside(engine, outside);
    state.wait_until(rx, |s| {
        s.text_starting("log:")
            == Some(
                "log:inner-cancel,inner-cancel,outer-outside,inner-outside,outer-cancel,outer-cancel,outer-outside,inner-cancel,inner-cancel,inner-outside",
            )
    });
}

#[test]
fn overlay_closing_prop_yields_cancel_and_press_outside_and_restores_on_reopen() {
    static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
    let app = r#"
import { mount, Overlay, signal, Text, View } from "nsh";

const outerClosing = signal<boolean | undefined>(undefined);
const innerClosing = signal(false);
const log = signal<string[]>([]);
const probes = signal(0);
const record = (entry: string) => log.update((items) => [...items, entry]);

function App() {
  return (
    <View style={{ flex: 1 }}>
      <View testID="outside" style={{ height: 40 }}>
        <Text>Outside</Text>
      </View>
      <View testID="toggle-inner" onPress={() => innerClosing.update((v) => !v)} style={{ height: 30 }}>
        <Text>ToggleInner</Text>
      </View>
      <View testID="toggle-outer" onPress={() => outerClosing.update((v) => !v)} style={{ height: 30 }}>
        <Text>ToggleOuter</Text>
      </View>
      <View testID="probe" onPress={() => probes.update((n) => n + 1)} style={{ height: 30 }}>
        <Text>Probe</Text>
      </View>
      <Text>{`state:outer=${Boolean(outerClosing())},inner=${innerClosing()}`}</Text>
      <Text>{`log:${log().join(",")}`}</Text>
      <Text>{`probes:${probes()}`}</Text>
      <Overlay
        testID="outer"
        closing={outerClosing()}
        onCancel={() => record("outer-cancel")}
        onPressOutside={() => record("outer-outside")}
      >
        <Text>OuterBody</Text>
      </Overlay>
      <Overlay
        testID="inner"
        closing={innerClosing()}
        onCancel={() => record("inner-cancel")}
        onPressOutside={() => record("inner-outside")}
      >
        <Text>InnerBody</Text>
      </Overlay>
    </View>
  );
}
mount(App);
"#;
    let dir = temporary_root().join(format!(
        "nsh-overlay-closing-{}-{}",
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let entry = dir.join("App.tsx");
    std::fs::write(&entry, app).unwrap();
    let bundle = nsh_bundler::bundle(&nsh_bundler::BundleOptions {
        entry,
        minify: false,
        split: false,
        ..Default::default()
    })
    .unwrap();
    let (tx, rx) = crossbeam_channel::unbounded();
    let engine = Engine::start(
        engine_config(App::Js(Bundle::source(bundle.code))),
        || ApproxTextEngine,
        ChannelSink(tx),
    )
    .unwrap();

    assert_closing_lifecycle(&engine, &rx);
    drop(engine);
    let _ = std::fs::remove_dir_all(&dir);
}

#[component]
fn RustOverlayClosingScreen() -> impl IntoElement {
    let outer_closing = signal(false);
    let inner_closing = signal(false);
    let log = signal(Vec::<&'static str>::new());
    let probes = signal(0usize);
    let record = move |entry: &'static str| log.update(|items| items.push(entry));
    view()
        .flex_1()
        .child(view().test_id("outside").h(px(40.0)).child(text("Outside")))
        .child(
            view()
                .test_id("toggle-inner")
                .h(px(30.0))
                .on_press(move || inner_closing.update(|v| *v = !*v))
                .child(text("ToggleInner")),
        )
        .child(
            view()
                .test_id("toggle-outer")
                .h(px(30.0))
                .on_press(move || outer_closing.update(|v| *v = !*v))
                .child(text("ToggleOuter")),
        )
        .child(
            view()
                .test_id("probe")
                .h(px(30.0))
                .on_press(move || probes.update(|n| *n += 1))
                .child(text("Probe")),
        )
        .child(text(move || {
            format!(
                "state:outer={},inner={}",
                outer_closing.get(),
                inner_closing.get()
            )
        }))
        .child(text(move || {
            log.with(|items| format!("log:{}", items.join(",")))
        }))
        .child(text(move || format!("probes:{}", probes.get())))
        .child(
            overlay()
                .test_id("outer")
                .closing(move || outer_closing.get())
                .on_cancel(move || record("outer-cancel"))
                .on_press_outside(move |_: &Point<Points>| record("outer-outside"))
                .child(text("OuterBody")),
        )
        .child(
            overlay()
                .test_id("inner")
                .closing(move || inner_closing.get())
                .on_cancel(move || record("inner-cancel"))
                .on_press_outside(move |_: &Point<Points>| record("inner-outside"))
                .child(text("InnerBody")),
        )
}

#[test]
fn rust_overlay_closing_yields_cancel_and_press_outside_and_restores_on_reopen() {
    let (tx, rx) = crossbeam_channel::unbounded();
    let engine = Engine::start(
        engine_config(App::Rust(Root::of::<RustOverlayClosingScreen>())),
        || ApproxTextEngine,
        ChannelSink(tx),
    )
    .unwrap();

    assert_closing_lifecycle(&engine, &rx);
}
