//! The provider signs in through rclone's browser callback. Neither an
//! authorization URL nor a token belongs in the file manager's history.
use super::{Accounts, CloudError, MANAGER, REQUEST, Request, connect, current, program, transfer};
use crate::prompt::{self, Button, Choice, Kind};
use crate::{status_center, t};
use anyhow::{Result, anyhow, bail, ensure};
use futures::{StreamExt, channel::mpsc};
use gpui::{App, AppContext, Window};
use rf_win::fileops::Tracker;
use serde_json::{Value, json};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::mpsc as sync;
use std::time::{Duration, Instant};

mod field;

fn check_name(name: &str, names: &[String]) -> Result<(), &'static str> {
    if !rf_core::hyperdrive::remote_usable(name) || name == "RCLONE_ENCRYPT_V0" {
        return Err(t!("hyperdrive adı için harf, rakam, boşluk veya _ - . + @ kullanın. Tek harf, başta tire ve başta veya sonda boşluk geçersizdir."));
    }
    if names.iter().any(|n| n == name) {
        return Err(t!("Bu adla bir hyperdrive hesabı zaten var."));
    }
    Ok(())
}

pub(super) fn busy() -> &'static str {
    t!("hyperdrive hesabı ekleniyor. İşlem bitince yeniden deneyin.")
}

fn title() -> &'static str {
    t!("hyperdrive hesabı ekle")
}

pub(crate) fn show(window: &mut Window, cx: &mut App) {
    let generation = {
        let state = MANAGER.lock();
        if !matches!(state.accounts, Accounts::Ready(_)) { return; }
        if state.configuring {
            drop(state);
            return prompt::notice(title(), busy().into(), window, cx);
        }
        state.generation
    };
    let owner = window.window_handle();
    prompt::show(title(), Some(t!("hyperdrive sağlayıcıları okunuyor…").into()), None, vec![Button::cancel()], window, cx);
    let loading = prompt::active_id(cx);
    cx.spawn(async move |cx| {
        let result = cx.background_spawn(async move {
            current(generation)?;
            if program().is_none() { return Err(CloudError::NotInstalled); }
            let client = connect()?;
            current(generation)?;
            let bytes = client.post(Request::Providers, REQUEST)?;
            let reply = serde_json::from_slice(&bytes).map_err(|_| CloudError::InvalidReply)?;
            Ok(providers(&reply))
        }).await;
        let _ = owner.update(cx, |_, window, cx| {
            if loading.is_none() || prompt::active_id(cx) != loading { return; }
            prompt::close(window, cx);
            if current(generation).is_err() { return; }
            match result {
                Ok(list) if !list.is_empty() => choose(generation, list, window, cx),
                Ok(_) => prompt::notice(title(), t!("Bu hyperdrive sürümünde desteklenen sağlayıcı bulunamadı.").into(), window, cx),
                Err(_) => prompt::notice(title(), t!("hyperdrive sağlayıcıları okunamadı. Hesapları yenileyip tekrar deneyin.").into(), window, cx),
            }
        });
    }).detach();
}

// One browser callback per helper. Hold this reservation through the last
// listremotes so a refresh cannot publish a partly configured account.
struct Reservation;

impl Drop for Reservation {
    fn drop(&mut self) {
        MANAGER.lock().configuring = false;
    }
}

fn start(generation: u64, setup: Setup, window: &mut Window, cx: &mut App) -> Result<(), String> {
    {
        let mut state = MANAGER.lock();
        if state.generation != generation || !matches!(state.accounts, Accounts::Ready(_)) {
            return Err(t!("hyperdrive hesapları değişti. Hesapları yenileyip tekrar deneyin.").into());
        }
        if state.configuring { return Err(busy().into()); }
        state.configuring = true;
    }
    let reservation = Reservation;
    let (tx, mut rx) = mpsc::unbounded::<(Question, sync::Sender<String>)>();
    let owner = window.window_handle();
    cx.spawn(async move |cx| {
        let mut active = None;
        while let Some((question, send)) = rx.next().await {
            let _ = owner.update(cx, |_, window, cx| {
                if current(generation).is_err() || prompt::active_id(cx).is_some() { return; }
                field::ask(question, false, move |value, _, _| {
                    let _ = send.send(value);
                    Ok(())
                }, window, cx);
                active = prompt::active_id(cx);
            });
        }
        // Closing this dialog drops the answer sender. A different prompt
        // must survive cancellation from the Status Center.
        let _ = owner.update(cx, |_, window, cx| {
            if active.is_some() && active == prompt::active_id(cx) { prompt::close(window, cx); }
        });
    }).detach();
    let id = status_center::start_with_id(cx, format!("{} · {}", title(), setup.name), move |tracker| {
        let _reservation = reservation;
        run(generation, setup, &tracker, tx)
    }, Some(Box::new(|_, cx| cx.refresh_windows())));
    status_center::mark_cloud(cx, id);
    Ok(())
}

fn uncertain() -> anyhow::Error {
    anyhow!(t!("hyperdrive hesabının eklenip eklenmediği doğrulanamadı. Tekrar denemeden önce hesapları kontrol edin."))
}

fn run(generation: u64, setup: Setup, tracker: &Tracker, questions: mpsc::UnboundedSender<(Question, sync::Sender<String>)>) -> Result<bool> {
    let disconnected = || anyhow!(t!("hyperdrive yanıt vermedi"));
    current(generation).map_err(|_| disconnected())?;
    ensure!(program().is_some(), "{}", CloudError::NotInstalled.message());
    let client = connect().map_err(|_| disconnected())?;
    ensure!(client.generation == generation, "{}", disconnected());
    let attempt = MANAGER.lock().attempt.clone().ok_or_else(disconnected)?;

    // config/create can replace an existing section. Serialize the last
    // check and the write even across windows in separate processes.
    let dir = super::data_dir().ok_or_else(disconnected)?;
    let lock = std::fs::File::options().create(true).truncate(false).write(true)
        .open(dir.join("setup.lock")).map_err(|_| disconnected())?;
    lock.try_lock().map_err(|_| anyhow!(busy()))?;
    let names = client.list_remotes(None).map_err(|_| disconnected())?;
    if let Err(message) = check_name(&setup.name, &names) {
        MANAGER.lock().publish(generation, Ok(names.into()));
        bail!("{}", message);
    }
    if tracker.cancel.load(Ordering::Relaxed) { return Ok(false); }
    let result = configure(&setup, tracker, |question| {
        let (send, receive) = sync::channel();
        questions.unbounded_send((question, send)).ok()?;
        loop {
            if current(generation).is_err() || tracker.cancel.load(Ordering::Relaxed) { return None; }
            match receive.recv_timeout(Duration::from_millis(200)) {
                Ok(value) => return Some(value),
                Err(sync::RecvTimeoutError::Timeout) => {}
                Err(_) => return None,
            }
        }
    }, |request, timeout| {
        current(generation)?;
        match request {
            Request::Stop(id) if !attempt.jobs.lock().remove(&id) => return Err(CloudError::Disconnected),
            _ => {}
        }
        let bytes = client.post(request, timeout)?;
        current(generation)?;
        let reply: Value = serde_json::from_slice(&bytes).map_err(|_| CloudError::InvalidReply)?;
        if matches!(request, Request::Create(_) | Request::Continue(..)) && let Some(id) = reply["jobid"].as_u64().filter(|n| *n > 0) {
            attempt.jobs.lock().insert(id);
        }
        if let Request::Status(id) = request && reply["finished"] == true && reply["id"] == id {
            attempt.jobs.lock().remove(&id);
        }
        Ok(reply)
    }, Instant::now, std::thread::sleep);
    drop(questions);
    if matches!(result, Ok(false)) && let Some(retitle) = &tracker.retitle {
        retitle(t!("Yeniden denemeden önce hyperdrive hesaplarını kontrol edin.").into());
    }
    let names = client.list_remotes(None);
    let present = names.as_ref().is_ok_and(|names| names.contains(&setup.name));
    MANAGER.lock().publish(generation, names.map(Into::into));
    match result {
        Ok(true) if !present => Err(uncertain()),
        other => other,
    }
}

const CONTROL: Duration = Duration::from_secs(5);
const CONSENT: Duration = Duration::from_secs(300);

fn configure(
    setup: &Setup, tracker: &Tracker, mut ask: impl FnMut(Question) -> Option<String>,
    mut call: impl FnMut(Request<'_>, Duration) -> Result<Value, CloudError>,
    now: impl Fn() -> Instant, mut wait: impl FnMut(Duration),
) -> Result<bool> {
    let mut answer: Option<(String, String)> = None;
    let mut browser = false;
    loop {
        if tracker.cancel.load(Ordering::Relaxed) { return Ok(false); }
        let request = match &answer {
            None => Request::Create(setup),
            Some((state, result)) => Request::Continue(setup, state, result),
        };
        let note = if browser { t!("hyperdrive için tarayıcıda oturum açın.") } else { t!("hyperdrive hesabı ayarlanıyor…") };
        (tracker.on_progress)(0, 0, Some(note.into()));
        let Some(output) = submit(request, tracker, &mut call, &now, &mut wait)? else { return Ok(false) };
        let Some((state, question)) = next(&output)? else { return Ok(true) };
        if tracker.cancel.load(Ordering::Relaxed) { return Ok(false); }
        let consent = question.name == "config_is_local";
        (tracker.on_progress)(0, 0, Some(t!("hyperdrive yanıtınızı bekliyor…").into()));
        let Some(value) = ask(question) else { return Ok(false) };
        browser = consent && value == "true";
        answer = Some((state, value));
    }
}

fn submit(
    request: Request<'_>, tracker: &Tracker,
    call: &mut impl FnMut(Request<'_>, Duration) -> Result<Value, CloudError>,
    now: &impl Fn() -> Instant, wait: &mut impl FnMut(Duration),
) -> Result<Option<Value>> {
    // Never repeat the write, even when the reply was lost.
    let submitted = call(request, REQUEST).map_err(|_| uncertain())?;
    let id = submitted["jobid"].as_u64().filter(|n| *n > 0).ok_or_else(uncertain)?;
    let instance = submitted["executeId"].as_str();
    let deadline = now() + CONSENT;
    let mut failures = 0;
    let mut stopping = None;
    loop {
        let cancel = tracker.cancel.load(Ordering::Relaxed);
        if stopping.is_none() && (cancel || now() >= deadline || failures >= 3) {
            let stopped = call(Request::Stop(id), CONTROL).is_ok_and(|r| r.is_object() && r.get("error").is_none());
            // A cancelled OAuth job can leave the loopback callback listening.
            let _ = call(Request::StopOAuth, CONTROL);
            stopping = Some((now() + Duration::from_secs(10), cancel && stopped));
        }
        let reply = call(Request::Status(id), CONTROL);
        match reply.as_ref().ok().and_then(|v| transfer::status(v, id, instance)) {
            Some(transfer::State::Finished(true)) => {
                let mut reply = reply.map_err(|_| uncertain())?;
                return Ok(Some(reply["output"].take()));
            }
            Some(transfer::State::Finished(false)) if matches!(stopping, Some((_, true))) => return Ok(None),
            Some(transfer::State::Finished(false)) => bail!("{}", t!("hyperdrive oturumu açılamadı. Yeniden denemeden önce hesapları kontrol edin.")),
            Some(transfer::State::Running) => failures = 0,
            None => failures += 1,
        }
        if stopping.is_some_and(|(until, _)| now() >= until) { return Err(uncertain()); }
        wait(Duration::from_millis(500));
    }
}

#[derive(Default)]
struct Question {
    name: String,
    help: String,
    examples: Vec<(String, String)>,
    default: String,
    required: bool,
    exclusive: bool,
    masked: bool,
    retry: bool,
}

impl Question {
    fn valid(&self, answer: &str) -> bool {
        if answer.is_empty() { return !self.required && (!self.exclusive || self.default.is_empty()); }
        !self.exclusive || self.examples.iter().any(|(v, _)| v == answer)
    }
}

fn providers(reply: &Value) -> Vec<(String, String)> {
    let mut list = Vec::new();
    if reply.get("error").is_some() { return list; }
    for item in reply["providers"].as_array().into_iter().flatten() {
        let Some(id) = item["Name"].as_str() else { continue };
        // Some older backend names contain spaces. This is an exact choice
        // from the helper and is used only as the JSON type, never as a path.
        if id.trim().is_empty() || id.chars().any(char::is_control) || id.contains(':')
            || list.iter().any(|(key, _)| key == id) { continue; }
        let label = match id {
            "drive" => "Google Drive",
            "onedrive" => "OneDrive",
            "dropbox" => "Dropbox",
            _ => item["Description"].as_str().unwrap_or(id),
        };
        list.push((id.to_owned(), label.to_owned()));
    }
    list.sort_by_key(|(id, label)| (match id.as_str() {
        "drive" => 0, "onedrive" => 1, "dropbox" => 2, _ => 3,
    }, label.to_lowercase()));
    list
}

fn scalar(v: &Value) -> Option<String> {
    match v {
        Value::Bool(_) | Value::Number(_) => Some(v.to_string()),
        Value::String(s) => Some(s.clone()),
        _ => None,
    }
}

fn next(output: &Value) -> Result<Option<(String, Question)>> {
    // The state can contain provider data. Only the question travels to
    // the dialog. Diagnostics can echo a credential, so never forward them.
    let state = output["State"].as_str().ok_or_else(uncertain)?;
    let retry = output["Error"].as_str().is_some_and(|s| !s.is_empty());
    if state.is_empty() {
        if retry || !output["Option"].is_null() { return Err(uncertain()); }
        return Ok(None);
    }
    let opt = &output["Option"];
    let name = opt["Name"].as_str().filter(|s| !s.is_empty()).ok_or_else(uncertain)?;
    let password = opt["IsPassword"] == true
        || ["secret", "password", "token", "private_key", "access_key"].iter().any(|key| name.contains(key));
    let mut examples = Vec::new();
    for example in opt["Examples"].as_array().into_iter().flatten() {
        let value = scalar(&example["Value"]).ok_or_else(uncertain)?;
        let help = example["Help"].as_str().unwrap_or_default().to_owned();
        examples.push((value, help));
    }
    if opt["Type"] == "bool" && examples.is_empty() {
        examples = vec![("true".into(), t!("Evet").into()), ("false".into(), t!("Hayır").into())];
    }
    // A provider can flag account and drive identifiers as sensitive too.
    // Keep its drive picker available, but never list password examples.
    let masked = password || opt["Sensitive"] == true && examples.is_empty();
    let default = scalar(&opt["Default"]).or_else(|| scalar(&opt["DefaultStr"])).unwrap_or_default();
    let question = Question {
        name: name.into(), help: opt["Help"].as_str().unwrap_or_default().into(), examples, default,
        required: opt["Required"] == true, exclusive: opt["Exclusive"] == true || opt["Type"] == "bool",
        masked, retry,
    };
    Ok(Some((state.into(), question)))
}

pub(super) struct Setup {
    name: String,
    backend: String,
    parameters: Value,
}

impl Setup {
    fn google(name: &str, read_only: bool, id: &str, secret: &str) -> Self {
        let scope = if read_only { "drive.readonly" } else { "drive" };
        let mut parameters = json!({"scope":scope});
        if !id.is_empty() {
            parameters["client_id"] = json!(id);
            parameters["client_secret"] = json!(secret);
        }
        Self { name: name.into(), backend: "drive".into(), parameters }
    }

    pub(super) fn body(&self, answer: Option<(&str, &str)>) -> Value {
        // Presets skip the common option list, never the backend's own
        // questions. Other backends supply all fields, including passwords.
        let all = !matches!(self.backend.as_str(), "drive" | "onedrive" | "dropbox");
        let mut opt = json!({"all":all, "obscure":true});
        if let Some((state, result)) = answer {
            opt["continue"] = json!(true);
            opt["state"] = json!(state);
            opt["result"] = json!(result);
        } else {
            opt["nonInteractive"] = json!(true);
        }
        let mut body = json!({"name":self.name, "parameters":self.parameters, "opt":opt, "_async":true});
        if answer.is_none() { body["type"] = json!(self.backend); }
        body
    }
}

fn choose(generation: u64, list: Vec<(String, String)>, window: &mut Window, cx: &mut App) {
    let question = Question {
        name: t!("Sağlayıcı").into(), help: t!("hyperdrive ile kullanacağınız sağlayıcıyı seçin.").into(),
        default: list[0].0.clone(), examples: list, required: true, exclusive: true, ..Default::default()
    };
    field::ask(question, false, move |backend, window, cx| {
        window.defer(cx, move |w, cx| {
            let note = match backend.as_str() {
                "drive" => t!("Google Drive için erişim iznini seçin. Paylaşılan Drive seçimi oturum açtıktan sonra yapılır."),
                "onedrive" => t!("OneDrive oturumunu tarayıcıda açtıktan sonra sürücünüzü seçin."),
                "dropbox" => t!("Tarayıcıda Dropbox oturumunu açıp erişimi onaylayın."),
                _ => t!("Yalnızca güvendiğiniz bir hesap ekleyin. Bazı sağlayıcılar yerel dosyalara erişebilir."),
            };
            prompt::show(title(), Some(format!("{backend} · {note}")), Some((String::new(), t!("Hesap adı").into())), vec![
                Button::new(t!("Devam"), Kind::Primary, move |text, w, cx| {
                    let name = text.unwrap_or_default();
                    {
                        let state = MANAGER.lock();
                        let Accounts::Ready(names) = &state.accounts else { return Err(t!("hyperdrive hesapları okunamadı").into()) };
                        check_name(&name, names)?;
                    }
                    if backend == "drive" {
                        w.defer(cx, move |w, cx| google(generation, name, w, cx));
                        Ok(())
                    } else {
                        start(generation, Setup { name, backend: backend.clone(), parameters: json!({}) }, w, cx)
                    }
                }), Button::cancel(),
            ], w, cx);
        });
        Ok(())
    }, window, cx);
}

fn google(generation: u64, name: String, window: &mut Window, cx: &mut App) {
    let id = Question {
        name: t!("İstemci kimliği").into(),
        help: t!("1. Google Cloud'da Drive API'yi etkinleştirin.\n2. OAuth izin ekranını ayarlayıp masaüstü istemcisi oluşturun.\n3. Kimliği buraya, gizli anahtarı sonraki ekrana girin. Boş bırakırsanız rclone'un ortak kimliği denenir. Bu kimlik yakında çalışmayabilir.").into(),
        ..Default::default()
    };
    field::ask(id, true, move |client_id, w, cx| {
        let name = name.clone();
        let client_id = client_id.trim().to_owned();
        w.defer(cx, move |w, cx| {
            if client_id.is_empty() {
                google_access(generation, name, client_id, String::new(), w, cx);
                return;
            }
            prompt::show_secret(t!("hyperdrive ile Google Drive"), Some(t!("Aynı istemcinin gizli anahtarını girin. Google iznini tarayıcıda onaylayın.").into()),
                t!("İstemci gizli anahtarı").into(), vec![
                    Button::new(t!("Devam"), Kind::Primary, move |text, w, cx| {
                        let secret = text.filter(|s| !s.trim().is_empty()).ok_or(t!("Bu alan zorunludur."))?;
                        let (name, id) = (name.clone(), client_id.clone());
                        w.defer(cx, move |w, cx| google_access(generation, name, id, secret, w, cx));
                        Ok(())
                    }),
                    Button::cancel(),
                ], w, cx);
        });
        Ok(())
    }, window, cx);
}

fn google_access(generation: u64, name: String, id: String, secret: String, window: &mut Window, cx: &mut App) {
    let access = Rc::new(Cell::new(0));
    let choice = Choice {
        label: t!("İzin").into(), options: vec![t!("Salt okunur").into(), t!("Tam erişim").into()],
        selected: access.clone(),
    };
    prompt::show_with(t!("hyperdrive ile Google Drive"), None, None, vec![choice], vec![
        Button::new(t!("Devam"), Kind::Primary, move |_, w, cx| {
            start(generation, Setup::google(&name, access.get() == 0, &id, &secret), w, cx)
        }),
        Button::cancel(),
    ], window, cx);
}

#[cfg(test)]
mod tests {
    use super::{CloudError, Request, Setup, Tracker, check_name, configure, json, next, providers};
    use std::sync::atomic::Ordering;
    use std::time::Instant;

    fn tracker() -> Tracker {
        Tracker::new(Box::new(|_, _, _| {}), Default::default())
    }

    fn setup() -> Setup {
        Setup { name: "Work".into(), backend: "onedrive".into(), parameters: json!({}) }
    }

    #[test]
    fn presets_come_first_and_only_installed_backends_are_offered() {
        assert!(providers(&json!({"error":"private","providers":[{"Name":"drive"}]})).is_empty());
        let list = providers(&json!({"providers":[{"Name":"s3","Description":"S3"}, {"Name":"dropbox"},
            {"Name":"drive"}, {"Name":"drive"}, {"Name":"onedrive"}, {"Name":":bad"}, {}]}));
        assert_eq!(list.iter().map(|(v, _)| v.as_str()).collect::<Vec<_>>(), ["drive","onedrive","dropbox","s3"]);
        let mut generic = setup();
        generic.backend = "s3".into();
        assert_eq!(Request::Create(&generic).parts().1["opt"]["all"], true);
        assert_eq!(Request::Providers.parts().0, "config/providers");
    }

    #[test]
    fn google_uses_only_supplied_credentials_and_keeps_parameters_across_questions() {
        let shared = Setup::google("My Drive", true, "", "");
        assert_eq!(shared.body(None)["parameters"], json!({"scope":"drive.readonly"}));
        let own = Setup::google("My Drive", false, "example", "example-secret");
        let first = own.body(None);
        let next = own.body(Some(("opaque", "true")));
        assert_eq!(first["parameters"], json!({"scope":"drive","client_id":"example","client_secret":"example-secret"}));
        assert_eq!(first["parameters"], next["parameters"]);
        assert_eq!(next["opt"]["obscure"], true);
        assert!(next.get("type").is_none());
    }

    #[test]
    fn closing_a_question_never_submits_an_answer_or_deletes_a_section() {
        let mut calls = Vec::new();
        let result = configure(&setup(), &tracker(), |_| None, |req, _| {
            calls.push(req.parts().0);
            match req {
                Request::Create(_) => Ok(json!({"jobid":2})),
                Request::Status(2) => Ok(json!({"id":2, "finished":true, "success":true,
                    "output":{"State":"next","Option":{"Name":"pass","IsPassword":true}}})),
                _ => panic!(),
            }
        }, Instant::now, |_| panic!());
        assert!(!result.unwrap());
        assert_eq!(calls, ["config/create","job/status"]);
    }

    #[test]
    fn account_names_are_case_sensitive_and_cannot_address_a_drive() {
        let existing = vec!["Work".into()];
        for bad in ["", "C", "a", "Work", " x", "a:", "Work,b=1", "RCLONE_ENCRYPT_V0"] {
            assert!(check_name(bad, &existing).is_err());
        }
        for good in ["work", "İzmir 2", "1"] { assert!(check_name(good, &existing).is_ok()); }
    }

    #[test]
    fn a_question_preserves_defaults_and_rejects_answers_outside_the_list() {
        let (_, q) = next(&json!({"State":"opaque", "Option":{"Name":"config_is_local",
            "Type":"bool","Default":true,"Required":true,"Exclusive":true}})).unwrap().unwrap();
        assert_eq!(q.default, "true");
        assert!(q.valid("false") && !q.valid("") && !q.valid("yes"));
        let (_, q) = next(&json!({"State":"opaque","Error":"private","Option":{
            "Name":"pass","IsPassword":true,"Required":true}})).unwrap().unwrap();
        assert!(q.masked && q.retry && q.valid("abc") && !q.valid(""));
        for invalid in [json!({}), json!({"State":"more"}), json!({"State":"","Error":"private"})] {
            assert!(next(&invalid).is_err());
        }
    }

    #[test]
    fn each_answer_continues_once_and_only_an_empty_state_finishes() {
        let mut calls = Vec::new();
        let mut job = 0;
        let result = configure(&setup(), &tracker(), |q| {
            assert_eq!(q.examples, [("id-1".to_string(), "Office".to_string())]);
            Some("id-1".into())
        }, |request, _| {
            let (method, body, _) = request.parts();
            calls.push(method);
            if method == "job/status" {
                let output = if job == 1 {
                    json!({"State":"opaque","Option":{"Name":"drive","Examples":[{"Value":"id-1","Help":"Office"}]}})
                } else { json!({"State":""}) };
                return Ok(json!({"id":job,"finished":true,"success":true,"output":output}));
            }
            assert_eq!(body["name"], "Work");
            assert_eq!(body["_async"], true);
            if job == 0 {
                assert_eq!(body["type"], "onedrive");
                assert_eq!(body["opt"]["nonInteractive"], true);
                assert_eq!(body["opt"]["all"], false);
            } else {
                assert!(body.get("type").is_none());
                assert_eq!(body["opt"]["continue"], true);
                assert_eq!(body["opt"]["state"], "opaque");
                assert_eq!(body["opt"]["result"], "id-1");
            }
            job += 1;
            Ok(json!({"jobid":job}))
        }, Instant::now, |_| panic!());
        assert!(result.unwrap());
        assert_eq!(calls, ["config/create", "job/status", "config/update", "job/status"]);
    }

    #[test]
    fn consent_times_out_without_exposing_the_provider_error() {
        let clock = std::cell::Cell::new(Instant::now());
        let mut stopped = false;
        let result = configure(&setup(), &tracker(), |_| panic!(), |req, _| match req {
            Request::Create(_) => Ok(json!({"jobid":3})),
            Request::Stop(3) => { stopped = true; Ok(json!({})) }
            Request::StopOAuth => Ok(json!({})),
            Request::Status(3) => Ok(json!({"id":3, "finished":stopped, "success":false, "error":"private"})),
            _ => panic!(),
        }, || clock.get(), |_| clock.set(clock.get() + super::CONSENT));
        assert!(stopped);
        assert!(!result.unwrap_err().to_string().contains("private"));
    }

    #[test]
    fn a_lost_write_is_never_replayed_and_cancellation_stops_consent() {
        let mut writes = 0;
        assert!(configure(&setup(), &tracker(), |_| panic!(), |_, _| {
            writes += 1;
            Err(CloudError::Timeout)
        }, Instant::now, |_| panic!()).is_err());
        assert_eq!(writes, 1);
        let tracker = tracker();
        let mut calls = Vec::new();
        let result = configure(&setup(), &tracker, |_| panic!(), |req, _| {
            calls.push(req.parts().0);
            match req {
                Request::Create(_) => {
                    tracker.cancel.store(true, Ordering::Relaxed);
                    Ok(json!({"jobid":5}))
                }
                Request::Stop(5) | Request::StopOAuth => Ok(json!({})),
                Request::Status(5) => Ok(json!({"id":5,"finished":true,"success":false,"error":"private"})),
                _ => panic!(),
            }
        }, Instant::now, |_| panic!());
        assert!(!result.unwrap());
        assert_eq!(calls, ["config/create","job/stop","config/oauthstop","job/status"]);
    }
}
