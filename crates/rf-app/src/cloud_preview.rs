//! A selection owns one preview. Nothing in the folder model gains a local path.
use super::*;
use crate::hyperdrive::transfer::temp::{self, Copies};
use crate::folder_view::QUICK_LOOK_OPEN;
use rf_core::{Entry, hyperdrive::CloudPath};
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
use std::time::Duration;

#[derive(Clone, PartialEq, Eq)]
struct Key {
    view: u64,
    service: u64,
    listing: u64,
    file: CloudPath,
    size: Option<u64>,
    modified: i64,
}

fn accepts(key: &Key, current: Option<&Key>, expected: &Arc<AtomicBool>, reply: &Arc<AtomicBool>) -> bool {
    current == Some(key) && Arc::ptr_eq(expected, reply) && !reply.load(Ordering::Relaxed)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Pane,
    Space,
    DirectLook,
}

enum State {
    Ask,
    Loading,
    Failed(String),
    Ready(Copies),
}

pub(super) struct CloudPreview {
    key: Key,
    entry: Entry,
    state: State,
    stop: Arc<AtomicBool>,
    tracked: Option<Arc<AtomicBool>>,
    action: Option<Action>,
    follow_from: Option<PathBuf>,
}

impl Drop for CloudPreview {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(cancel) = &self.tracked { cancel.store(true, Ordering::Relaxed); }
    }
}

impl CloudPreview {
    fn new(key: Key, entry: Entry) -> Self {
        Self { key, entry, state: State::Ask, stop: Arc::default(), tracked: None, action: None, follow_from: None }
    }

    pub(super) fn target(&self) -> Option<(PathBuf, Entry)> {
        let State::Ready(copies) = &self.state else { return None };
        // Text and video previews skip zero-byte files. A listing can lack
        // a size even when the explicitly downloaded file has content.
        let mut entry = self.entry.clone();
        entry.size = copies.bytes;
        Some((copies.paths[0].clone(), entry))
    }

    fn show(&mut self, action: Option<Action>, cx: &App) {
        let State::Ready(copies) = &mut self.state else { return };
        let path = copies.paths[0].clone();
        let settings = cx.global::<crate::settings::Settings>();
        if action == Some(Action::Space) && settings.space_quicklook {
            copies.retain();
            crate::quicklook::space(path, PathBuf::from(&settings.quicklook_path));
            return;
        }
        if action == Some(Action::Space) && settings.space_seer {
            copies.retain();
            crate::seer::space(path);
            return;
        }
        let open = QUICK_LOOK_OPEN.load(Ordering::Relaxed);
        let explicit = matches!(action, Some(Action::Space | Action::DirectLook));
        if !settings.directlook_enabled || !explicit && !open { return; }
        // Only the owner lookup sees the cloud address. IPC needs the marked local copy.
        let address = self.key.file.address();
        let mut last = LOOK_FOLLOWED.lock().unwrap();
        // Another window can have taken over DirectLook during a slow download.
        if !explicit && (self.follow_from.is_none() || *last != self.follow_from || last.as_ref() == Some(&address)) {
            return;
        }
        self.follow_from = Some(address.clone());
        *last = Some(address);
        drop(last);
        copies.retain();
        let follow = open && action != Some(Action::Space);
        use crate::look::ipc::{Msg, send};
        send(if follow { Msg::Follow(path) } else { Msg::Toggle(path) }, !follow);
        QUICK_LOOK_OPEN.store(true, Ordering::Relaxed);
    }

    pub(super) fn placeholder(&self, p: &Palette, cx: &Context<Workspace>) -> Option<AnyElement> {
        let mut panel = v_flex().size_full().items_center().justify_center().gap_2().p_3()
            .text_color(p.text_secondary).text_size(px(13.)).overflow_hidden();
        match &self.state {
            State::Ready(_) => return None,
            State::Loading => return Some(panel.child(format!("hyperdrive · {}", t!("İndiriliyor"))).into_any_element()),
            State::Failed(reason) => panel = panel.child(reason.clone()),
            State::Ask => {}
        }
        let mut label = t!("İndir ve önizle").to_string();
        if let Some(size) = self.key.size { label.push_str(&format!(" ({})", format::size(size))); }
        let key = self.key.clone();
        Some(panel.child(div().id("hyperdrive-preview").role(Role::Button).aria_label(label.clone())
            .cursor_pointer().px_3().py_2().rounded(theme::RADIUS).text_color(p.accent)
            .hover(|s| s.bg(p.hover)).child(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.cloud_key(cx).is_some_and(|(k, _)| k == key) {
                    this.request_cloud_preview(Action::Pane, cx);
                }
            }))).into_any_element())
    }
}

impl Workspace {
    fn cloud_key(&self, cx: &App) -> Option<(Key, Entry)> {
        let view = self.active_tab();
        let (service, listing, file, size, entry) = view.read(cx).cloud_file()?;
        Some((Key { view: view.entity_id().as_u64(), service, listing, file, size, modified: entry.modified_ms }, entry))
    }

    // A second request for the same selection has a different cancel flag. The
    // first completion cannot open a viewer even after an A -> B -> A walk.
    fn cloud_finished(&mut self, stop: &Arc<AtomicBool>, result: Result<Copies, String>, cx: &mut Context<Self>) {
        let current = self.cloud_key(cx);
        let Some(preview) = &mut self.cloud_preview else { return };
        if !accepts(&preview.key, current.as_ref().map(|(k, _)| k), &preview.stop, stop) { return; }
        let action = preview.action.take();
        preview.state = match result {
            Ok(files) => State::Ready(files),
            Err(_) if preview.tracked.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)) => State::Ask,
            Err(reason) => State::Failed(reason),
        };
        preview.tracked = None;
        preview.show(action, cx);
        cx.notify();
    }

    pub(super) fn request_cloud_preview(&mut self, action: Action, cx: &mut Context<Self>) {
        let Some((key, entry)) = self.cloud_key(cx) else { return };
        let settings = cx.global::<crate::settings::Settings>();
        if action == Action::Space && !settings.space_quicklook && !settings.space_seer && !settings.directlook_enabled { return; }
        if let Some(preview) = &mut self.cloud_preview && preview.key == key && matches!(preview.state, State::Ready(_)) {
            preview.show(Some(action), cx);
            cx.notify();
            return;
        }
        self.cloud_preview = None;
        let mut preview = CloudPreview::new(key.clone(), entry);
        preview.action = Some(action);
        preview.state = State::Loading;
        let this = cx.entity().downgrade();
        let token = preview.stop.clone();
        let cancel = temp::tracked(key.service, vec![key.file], cx, move |copies, cx| {
            let _ = this.update(cx, |ws, cx| {
                ws.cloud_finished(&token, copies.ok_or_else(|| t!("hyperdrive dosyayı indiremedi.").to_string()), cx);
            });
        });
        // The request token stays unique. Forward selection changes to the operation's flag.
        if let Some(cancel) = cancel {
            preview.tracked = Some(cancel);
        } else {
            return;
        }
        self.cloud_preview = Some(preview);
        cx.notify();
    }

    pub(super) fn sync_cloud_preview(&mut self, pane: bool, active: bool, cx: &mut Context<Self>) {
        let Some((key, entry)) = self.cloud_key(cx) else {
            self.cloud_preview = None;
            return;
        };
        let open = QUICK_LOOK_OPEN.load(Ordering::Relaxed);
        if self.cloud_preview.as_ref().is_some_and(|p| p.key != key) { self.cloud_preview = None; }
        let follow_from = if open {
            let last = LOOK_FOLLOWED.lock().unwrap();
            let ours = self.cloud_preview.as_ref().and_then(|p| p.follow_from.as_ref());
            if active || ours == last.as_ref() { last.clone() } else { None }
        } else { None };
        if !pane && follow_from.is_none() && !self.cloud_preview.as_ref().is_some_and(|p| matches!(p.action, Some(Action::Space | Action::DirectLook))) {
            self.cloud_preview = None;
            return;
        }
        if let Some(preview) = &mut self.cloud_preview {
            preview.follow_from = follow_from;
            if preview.follow_from.is_some() && active { preview.show(None, cx); }
            return;
        }
        let mut preview = CloudPreview::new(key.clone(), entry);
        preview.follow_from = follow_from;
        if temp::automatic(key.size) {
            preview.state = State::Loading;
            let stop = preview.stop.clone();
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(250)).await;
                if stop.load(Ordering::Relaxed) { return; }
                let cancel = stop.clone();
                let (tx, rx) = futures::channel::oneshot::channel();
                let _ = std::thread::Builder::new().name("hyperdrive-preview".into()).spawn(move || {
                    let tracker = rf_win::fileops::Tracker::new(Box::new(|_, _, _| {}), cancel);
                    let result = temp::download(key.service, vec![key.file], true, &tracker);
                    let _ = tx.send(result);
                });
                let result = match rx.await {
                    Ok(Ok(Some(files))) => Ok(files),
                    Ok(Err(e)) => Err(e.to_string()),
                    _ => Err(t!("hyperdrive dosyayı indiremedi.").to_string()),
                };
                let _ = this.update(cx, |ws, cx| ws.cloud_finished(&stop, result, cx));
            }).detach();
        }
        self.cloud_preview = Some(preview);
    }
}

#[cfg(test)]
mod tests {
    use super::{Arc, AtomicBool, CloudPath, Key, Ordering, accepts};

    #[test]
    fn a_late_download_cannot_open_another_selection_or_a_second_request() {
        let file = CloudPath::root("work").unwrap().child("photo.jpg").unwrap();
        let key = Key { view: 1, service: 2, listing: 3, file, size: Some(4), modified: 5 };
        let flag: Arc<AtomicBool> = Arc::default();
        let valid = |current: Option<&Key>| accepts(&key, current, &flag, &flag);
        assert!(valid(Some(&key)));
        assert!(!valid(None));
        for stale in [
            Key { view: 2, ..key.clone() },
            Key { service: 3, ..key.clone() },
            Key { listing: 4, ..key.clone() },
            Key { file: CloudPath::root("home").unwrap().child("photo.jpg").unwrap(), ..key.clone() },
            Key { size: None, ..key.clone() },
            Key { modified: 6, ..key.clone() },
        ] {
            assert!(!valid(Some(&stale)));
        }
        assert!(!accepts(&key, Some(&key), &flag, &Arc::default()));
        flag.store(true, Ordering::Relaxed);
        assert!(!valid(Some(&key)));
    }
}
