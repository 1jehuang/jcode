//! Native Safari scripting without an extension or Xcode.
//! Only dedicated single-tab windows created by this process are targetable.
//! Existing user pages are never marked or adopted. Native window identity,
//! layout, URL and a nonenumerable marker on our own page guard every action.
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::OnceLock,
    time::{Duration, Instant},
};

pub const BACKEND: &str = "safari_applescript";
pub const SETUP_HELP: &str = "Explicitly enable Safari Develop > Allow JavaScript from Apple Events (or Settings > Developer > Automation). Use setup to request normal macOS Automation consent, or authorize Jcode in System Settings > Privacy & Security > Automation. Jcode never changes Safari settings. Open a normal webpage before checking status. No Xcode or extension is required.";
const MARKER: &str = "__jcode_owned_safari_session";
const READY_SENTINEL: &str = "jcode-safari-ready";
const NAVIGATION_MARKER: &str = "__jcode_owned_safari_navigation";
const PENDING_NAVIGATION_LIMIT: Duration = Duration::from_secs(30);
fn readiness_probe_response(value: &str) -> bool {
    value == READY_SENTINEL
}

#[derive(Clone)]
struct Session {
    owner: String,
    url: String,
    token: String,
    pending_navigation: Option<(String, Instant)>,
}
fn sessions() -> &'static tokio::sync::Mutex<HashMap<i64, Session>> {
    static SESSIONS: OnceLock<tokio::sync::Mutex<HashMap<i64, Session>>> = OnceLock::new();
    SESSIONS.get_or_init(Default::default)
}

const SUPPORTED_ACTIONS: &[&str] = &[
    "listTabs",
    "newSession",
    "setActiveTab",
    "getActiveTab",
    "navigate",
    "getContent",
    "getInteractables",
    "evaluate",
    "click",
    "type",
    "fillForm",
    "waitFor",
    "scroll",
    "closeTab",
];

pub fn capabilities() -> Value {
    json!({
        "supported":SUPPORTED_ACTIONS,
        "unsupported":["screenshot","listFrames","uploadFile"],
        "tab_identity":"Jcode-session-owned dedicated single-tab window ID plus owned-page token; layout or external URL/document drift invalidates handle; handles expire with this process",
        "existing_user_tabs":"metadata-only, cannot be adopted or selected",
        "events":"synthetic DOM events, not trusted native input",
        "frames":"top frame only", "extension_required":false,
        "selection":"validates dedicated session without bringing Safari to foreground",
        "snapshot":"DOM text and selector annotations, not an accessibility tree",
        "drift_recovery":"create newSession with the desired URL; never adopt a changed document, including same-URL reloads",
        "identity_limit":"Safari exposes no durable native tab ID; concurrent user tab replacement during explicitly requested navigation, including its bounded pending phase, cannot be perfectly distinguished"
    })
}

fn quote(text: &str) -> String {
    format!(
        "\"{}\"",
        text.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\r', "\\r")
            .replace('\n', "\\n")
    )
}

#[cfg(test)]
type ScriptStub = Box<dyn FnMut(Option<&str>, &str) -> Result<String>>;
#[cfg(test)]
tokio::task_local! {
    static SCRIPT_STUB: std::cell::RefCell<ScriptStub>;
}

async fn run(language: Option<&str>, source: &str, timeout_ms: u64) -> Result<String> {
    #[cfg(test)]
    if let Ok(result) = SCRIPT_STUB.try_with(|stub| stub.borrow_mut()(language, source)) {
        return result;
    }
    if !cfg!(target_os = "macos") {
        bail!("Safari AppleScript is available only on macOS");
    }
    let mut cmd = tokio::process::Command::new("/usr/bin/osascript");
    if let Some(language) = language {
        cmd.args(["-l", language]);
    }
    cmd.arg("-e")
        .arg(source)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(
        Duration::from_millis(timeout_ms.clamp(100, 30_000)),
        cmd.output(),
    )
    .await
    .context("Safari scripting timed out; the subprocess was killed, no settings were changed")??;
    if !output.status.success() {
        bail!(
            "Safari scripting failed: {}. {}",
            String::from_utf8_lossy(&output.stderr).trim(),
            SETUP_HELP
        );
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_string())
}

fn permission_script(ask: bool) -> String {
    // Explicit void-pointer binding is required for NSAppleEventDescriptor.aeDesc
    // in JXA. The inferred CoreServices struct-pointer binding is incompatible.
    format!(
        "ObjC.import('Cocoa'); ObjC.bindFunction('AEDeterminePermissionToAutomateTarget',['int',['void *','unsigned int','unsigned int','bool']]); const d=$.NSAppleEventDescriptor.descriptorWithBundleIdentifier('com.apple.Safari'); $.AEDeterminePermissionToAutomateTarget(d.aeDesc, 0x2a2a2a2a, 0x2a2a2a2a, {ask});"
    )
}
async fn automation_permission(ask: bool) -> Result<i32> {
    run(
        Some("JavaScript"),
        &permission_script(ask),
        if ask { 15_000 } else { 1500 },
    )
    .await?
    .parse()
    .context("Invalid Safari Automation preflight result")
}
fn safari(body: &str) -> String {
    format!(
        "if application \"Safari\" is not running then error \"Safari is not running\"\ntell application \"Safari\"\n{body}\nend tell"
    )
}

pub async fn status() -> Result<Value> {
    let mut result = json!({"backend":BACKEND,"browser":"safari","connected_browser":null,"ready":false,"capabilities":capabilities(),"setup_help":SETUP_HELP,"javascript_permission":"unverified"});
    if !cfg!(target_os = "macos") {
        result["reason"] = json!("macOS required");
        return Ok(result);
    }
    match automation_permission(false).await {
        Ok(code) => result["automation_permission_code"] = json!(code),
        Err(error) => {
            result["reason"] = json!(error.to_string());
            return Ok(result);
        }
    }
    if result["automation_permission_code"] != 0 {
        result["reason"] =
            json!("Automation permission not granted; status never requests permission");
        return Ok(result);
    }
    // Constant-only probe reads/mutates no user page content and creates no tabs.
    let probe = safari(&format!(
        "if (count of windows) is 0 then return \"no_document\"\nreturn do JavaScript {} in current tab of front window",
        quote(&serde_json::to_string(READY_SENTINEL)?)
    ));
    match run(None, &probe, 1500).await {
        Ok(value) if readiness_probe_response(&value) => {
            result["ready"] = json!(true);
            result["connected_browser"] = json!("safari");
            result["javascript_permission"] = json!("verified by constant nonmutating probe");
        }
        Ok(value) => result["reason"] = json!(value),
        Err(error) => result["reason"] = json!(error.to_string()),
    }
    Ok(result)
}

pub async fn setup() -> Result<Value> {
    if !cfg!(target_os = "macos") {
        return status().await;
    }
    // Only explicit setup requests normal macOS consent. Never touch Safari's
    // JavaScript setting, TCC databases, defaults, or Accessibility controls.
    match automation_permission(true).await {
        Ok(0) => status().await,
        Ok(code) => Ok(
            json!({"backend":BACKEND,"browser":"safari","ready":false,"automation_permission_code":code,"setup_help":SETUP_HELP,"capabilities":capabilities()}),
        ),
        Err(error) => Ok(
            json!({"backend":BACKEND,"browser":"safari","ready":false,"reason":error.to_string(),"setup_help":SETUP_HELP,"capabilities":capabilities()}),
        ),
    }
}

fn valid_url(value: &str) -> Result<()> {
    let url = url::Url::parse(value).context("A valid absolute URL is required")?;
    if !matches!(url.scheme(), "https" | "http" | "about" | "file") {
        bail!("Unsupported Safari navigation scheme");
    }
    if value.chars().any(char::is_control) {
        bail!("URL contains control characters");
    }
    Ok(())
}
fn validate(action: &str, params: &Value) -> Result<()> {
    if !params.is_object() {
        bail!("Safari params must be an object");
    }
    if params.get("frameId").is_some_and(|v| v != 0) || params["allFrames"] == true {
        bail!("Safari AppleScript supports only the top frame; frame targeting is unsupported");
    }
    if !SUPPORTED_ACTIONS.contains(&action) {
        bail!(
            "Safari AppleScript does not support '{action}' (screenshot, frames and upload require a different provider)"
        );
    }
    if let Some(url) = params.get("url").and_then(Value::as_str) {
        valid_url(url)?;
    }
    Ok(())
}

fn window_target_script(id: i64) -> String {
    format!(
        "set targetWindow to window id {id}\nif (count of tabs of targetWindow) is not 1 then error \"Safari session layout changed; refusing stale handle. Create new_tab at the desired URL\"\nset targetTab to current tab of targetWindow"
    )
}

fn target_script(id: i64, session: &Session) -> String {
    let check = format!("String(window[{MARKER:?}]==={})", json!(session.token));
    format!(
        "{}\nif URL of targetTab is not {} then error \"Safari session URL changed; refusing stale handle. Create new_tab at the desired URL\"\nif (do JavaScript {} in targetTab) is not \"true\" then error \"Safari session document changed; refusing stale handle, including same-URL reloads. Create new_tab at the desired URL\"",
        window_target_script(id),
        quote(&session.url),
        quote(&check)
    )
}
fn marker_script(token: &str) -> String {
    format!(
        "if(!window[{MARKER:?}])Object.defineProperty(window,{MARKER:?},{{value:{token},enumerable:false}});if(window[{MARKER:?}]!=={token})throw Error('Safari ownership marker collision');'ok'",
        token = json!(token)
    )
}

fn cleanup_script(id: i64, token: &str) -> String {
    let check = format!("String(window[{MARKER:?}]==={})", json!(token));
    safari(&format!(
        "set targetWindow to window id {id}\nif (count of tabs of targetWindow) is not 1 then return \"preserved: layout changed\"\nset targetTab to current tab of targetWindow\nif (do JavaScript {} in targetTab) is not \"true\" then return \"preserved: ownership unverified\"\nclose targetWindow\nreturn \"closed: token ownership attested\"",
        quote(&check)
    ))
}
fn create_script(bootstrap: &str, token: &str) -> String {
    // Resolve the new window by the native ID set difference, never front-window
    // index. Concurrent creations make this ambiguous and are refused.
    safari(&format!(
        "set previousIDs to id of every window\nmake new document with properties {{URL:{}}}\nset currentIDs to id of every window\nset candidates to {{}}\nrepeat with candidateID in currentIDs\nset nativeID to contents of candidateID\nif nativeID is not in previousIDs then set end of candidates to nativeID\nend repeat\nif (count of candidates) is not 1 then error \"Could not identify dedicated new Safari window safely\"\nset targetID to item 1 of candidates\nset targetWindow to window id targetID\nif (count of tabs of targetWindow) is not 1 then error \"New Safari window is not single-tab\"\nset targetTab to current tab of targetWindow\nif URL of targetTab is not {} then error \"Dedicated Safari bootstrap URL changed; refusing adoption\"\ndo JavaScript {} in targetTab\nreturn ((id of targetWindow) as text) & linefeed & (URL of targetTab)",
        quote(bootstrap),
        quote(bootstrap),
        quote(&marker_script(token))
    ))
}
const LOAD_WAIT: &str = "set lastURL to URL of targetTab\nset stableReads to 0\nrepeat 300 times\ndelay 0.1\nset thisURL to URL of targetTab\nset readyState to do JavaScript \"document.readyState\" in targetTab\nif thisURL is lastURL and readyState is \"complete\" then\nset stableReads to stableReads + 1\nelse\nset stableReads to 0\nend if\nset lastURL to thisURL\nif stableReads is greater than or equal to 5 then exit repeat\nend repeat\nif stableReads is less than 5 then error \"Safari navigation did not settle before the bounded deadline\"";

fn navigation_script(target: &str, url: &str, token: &str, wait: bool) -> String {
    let settling = if wait {
        format!("delay 0.1\n{LOAD_WAIT}\n")
    } else {
        String::new()
    };
    let marker = if wait {
        format!(
            "do JavaScript {} in targetTab\n",
            quote(&marker_script(token))
        )
    } else {
        String::new()
    };
    safari(&format!(
        "{target}\nset URL of targetTab to {}\n{settling}if (count of tabs of targetWindow) is not 1 then error \"Dedicated Safari window layout changed during navigation\"\n{marker}return URL of targetTab",
        quote(url)
    ))
}

// The receipt distinguishes a retried binding from the previous same-URL document.
fn pending_navigation_js(session: &Session, nonce: &str) -> String {
    format!(
        "JSON.stringify((()=>{{const url=String(document.URL||location.href);const own=window[{MARKER:?}]==={token};if(url!==String(location.href))return {{bound:false,url}};if(!(own&&window[{NAVIGATION_MARKER:?}]==={nonce})&&own&&url==={previous})return {{bound:false,url}};{marker};Object.defineProperty(window,{NAVIGATION_MARKER:?},{{value:{nonce},enumerable:false,configurable:true}});return {{bound:true,url}};}})())",
        token = json!(session.token),
        nonce = json!(nonce),
        previous = json!(session.url),
        marker = marker_script(&session.token)
    )
}

async fn bind_pending_navigation(
    id: i64,
    session: &mut Session,
    timeout: u64,
    wait: bool,
) -> Result<()> {
    let Some((nonce, started)) = session.pending_navigation.clone() else {
        return Ok(());
    };
    let deadline =
        (Instant::now() + Duration::from_millis(timeout)).min(started + PENDING_NAVIGATION_LIMIT);
    let source = safari(&format!(
        "{}\nset response to do JavaScript {} in targetTab\nif (count of tabs of targetWindow) is not 1 then error \"Safari session layout changed during navigation\"\nreturn response & linefeed & (URL of targetTab)",
        window_target_script(id),
        quote(&pending_navigation_js(session, &nonce))
    ));
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        anyhow::ensure!(
            !remaining.is_zero(),
            "Safari navigation is still pending; retry wait or create new_tab"
        );
        let value = run(None, &source, remaining.as_millis() as u64).await?;
        let (response, actual_url) = value
            .rsplit_once('\n')
            .context("Safari omitted pending navigation URL receipt")?;
        let receipt: Value = serde_json::from_str(response)?;
        if receipt["bound"]
            .as_bool()
            .context("Safari omitted navigation ownership receipt")?
        {
            anyhow::ensure!(
                receipt["url"].as_str() == Some(actual_url),
                "Safari document changed during navigation attestation"
            );
            valid_url(actual_url)?;
            session.url = actual_url.to_owned();
            session.pending_navigation = None;
            return Ok(());
        }
        anyhow::ensure!(
            wait,
            "Safari navigation is still pending; use wait or retry before page actions"
        );
        tokio::time::sleep(remaining.min(Duration::from_millis(50))).await;
    }
}

async fn create(owner: &str, params: &Value, timeout: u64) -> Result<Value> {
    let url = params
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("about:blank");
    valid_url(url)?;
    let token = uuid::Uuid::new_v4().to_string();
    let bootstrap = format!("about:blank#jcode-safari-{token}");
    let identity = run(None, &create_script(&bootstrap, &token), timeout).await.with_context(|| format!("New Safari window ownership could not be attested. A blank bootstrap window at {bootstrap} may have been left intact; no unverified window will be closed"))?;
    let (id, initial_url) = identity
        .split_once('\n')
        .context("Safari omitted new window identity")?;
    if initial_url != bootstrap {
        bail!(
            "Safari bootstrap URL changed before initialization; refusing to adopt or close the window"
        );
    }
    let id: i64 = id.parse().context("Invalid Safari window ID")?;
    let bootstrap_session = Session {
        owner: owner.into(),
        url: bootstrap,
        token: token.clone(),
        pending_navigation: None,
    };
    let target = target_script(id, &bootstrap_session);
    let wait = params["wait"].as_bool().unwrap_or(true);
    let pending = (!wait).then(|| (uuid::Uuid::new_v4().to_string(), Instant::now()));
    let initialize = navigation_script(&target, url, &token, wait);
    match run(None, &initialize, timeout).await {
        Ok(actual_url) => {
            sessions().lock().await.insert(
                id,
                Session {
                    owner: owner.into(),
                    url: if wait {
                        actual_url.clone()
                    } else {
                        bootstrap_session.url
                    },
                    token,
                    pending_navigation: pending,
                },
            );
            let mut result = json!({"tabId":id,"windowId":id,"url":if wait { actual_url } else { url.to_owned() }});
            if !wait {
                result["pending"] = json!(true);
            }
            Ok(result)
        }
        Err(error) => {
            // Attest token ownership, not merely URL equality. If permission
            // or identity is unavailable, leave the window intact.
            let cleanup = run(None, &cleanup_script(id, &token), 1500).await;
            bail!(
                "Failed to initialize dedicated Safari window {id}: {error}. Cleanup result: {}",
                cleanup.unwrap_or_else(|_| {
                    "ownership/permission unavailable; window left intact to protect user tabs"
                        .into()
                })
            );
        }
    }
}

fn owned_session(owned: &HashMap<i64, Session>, owner: &str, id: i64) -> Result<Session> {
    let session = owned
        .get(&id)
        .context("Unknown Safari session handle; create a new dedicated tab")?;
    if session.owner != owner {
        bail!(
            "Safari tab handle belongs to another Jcode session; create a dedicated tab for this session"
        );
    }
    anyhow::ensure!(
        !session
            .pending_navigation
            .as_ref()
            .is_some_and(|(_, started)| started.elapsed() >= PENDING_NAVIGATION_LIMIT),
        "Safari pending navigation expired; create new_tab to recover ownership"
    );
    Ok(session.clone())
}

fn own_tabs(owned: &HashMap<i64, Session>, owner: &str, windows: &[i64]) -> Vec<Value> {
    windows
        .iter()
        .filter_map(|id| {
            owned
                .get(id)
                .filter(|s| s.owner == owner)
                .map(|s| json!({"tabId":id,"windowId":id,"url":s.url}))
        })
        .collect()
}

/// Session-scoped entry point for shared daemons. Ownership is checked before
/// permission probing, and again under the serialized operation lock.
pub async fn request_for(owner: &str, action: &str, params: Value) -> Result<Value> {
    anyhow::ensure!(
        !owner.trim().is_empty(),
        "Safari page operations require a Jcode session identity"
    );
    validate(action, &params)?;
    let creating = action == "newSession" || (action == "navigate" && params["newTab"] == true);
    if !creating && action != "listTabs" {
        let id = params["tabId"]
            .as_i64()
            .context("Safari requires tab_id from new_tab; existing user tabs cannot be adopted")?;
        let owned = sessions().lock().await;
        owned_session(&owned, owner, id)?;
    }
    if automation_permission(false).await? != 0 {
        bail!(
            "Safari Automation permission is not granted. {}",
            SETUP_HELP
        );
    }
    let timeout = params
        .get("timeoutMs")
        .or_else(|| params.get("timeout"))
        .and_then(Value::as_u64)
        .unwrap_or(5000)
        .clamp(100, 30_000);
    if creating {
        return create(owner, &params, timeout).await;
    }
    let mut owned = sessions().lock().await;
    if action == "listTabs" {
        let source = safari(
            "set rows to {}\nrepeat with w in windows\nset end of rows to (id of w) as text\nend repeat\nset AppleScript's text item delimiters to \",\"\nreturn \"[\" & (rows as text) & \"]\"",
        );
        let windows: Vec<i64> = serde_json::from_str(&run(None, &source, timeout).await?)?;
        owned.retain(|id, _| windows.contains(id));
        return Ok(
            json!({"tabs":own_tabs(&owned, owner, &windows),"windows":own_tabs(&owned, owner, &windows).into_iter().map(|tab| json!({"windowId":tab["windowId"],"tabs":[tab]})).collect::<Vec<_>>(),"user_windows":windows,"note":"Only dedicated sessions owned by this Jcode session are targetable; other windows are read-only metadata"}),
        );
    }
    let id = params["tabId"]
        .as_i64()
        .context("Safari requires tab_id from new_tab; existing user tabs cannot be adopted")?;
    let mut session = owned_session(&owned, owner, id)?;
    if params
        .get("windowId")
        .and_then(Value::as_i64)
        .is_some_and(|w| w != id)
    {
        bail!("Safari window_id does not match session tab_id");
    }
    if session.pending_navigation.is_some() {
        let wait = action == "waitFor"
            || (action == "navigate" && params["wait"].as_bool().unwrap_or(true));
        bind_pending_navigation(id, &mut session, timeout, wait).await?;
        owned.insert(id, session.clone());
    }
    let target = target_script(id, &session);
    if action == "closeTab" {
        run(
            None,
            &safari(&format!("{target}\nclose targetWindow\nreturn \"closed\"")),
            timeout,
        )
        .await?;
        owned.remove(&id);
        return Ok(json!({"closed":true,"tabId":id,"windowId":id}));
    }
    if matches!(action, "getActiveTab" | "setActiveTab") {
        run(
            None,
            &safari(&format!("{target}\nreturn \"validated\"")),
            timeout,
        )
        .await?;
        return Ok(json!({"tabId":id,"windowId":id,"url":session.url,"foreground_changed":false}));
    }
    if action == "navigate" {
        let url = params["url"].as_str().context("url required")?;
        valid_url(url)?;
        let wait = params["wait"].as_bool().unwrap_or(true);
        let source = navigation_script(&target, url, &session.token, wait);
        if !wait {
            let pending = (uuid::Uuid::new_v4().to_string(), Instant::now());
            run(None, &source, timeout).await?;
            // Failed or cancelled dispatch must not authorize adopting a replacement document.
            session.pending_navigation = Some(pending);
            owned.insert(id, session.clone());
            return Ok(json!({"navigated":true,"tabId":id,"windowId":id,"url":url,"pending":true}));
        }
        let actual_url = run(None, &source, timeout).await?;
        owned.insert(
            id,
            Session {
                owner: session.owner,
                url: actual_url.clone(),
                token: session.token,
                pending_navigation: None,
            },
        );
        return Ok(json!({"navigated":true,"tabId":id,"windowId":id,"url":actual_url}));
    }
    let js = action_script(action, &params)?;
    let poll = if action == "waitFor" {
        format!(
            "repeat 300 times\nif response is \"{{\\\"found\\\":true}}\" then exit repeat\ndelay 0.1\nset response to do JavaScript {} in targetTab\nend repeat\nif response is not \"{{\\\"found\\\":true}}\" then error \"Safari wait condition was not satisfied\"",
            quote(&js)
        )
    } else {
        String::new()
    };
    let navigation = if matches!(action, "click" | "type" | "evaluate") {
        // Only an explicitly requested potentially navigating action can renew
        // our marker. Ordinary reads/waits never adopt an external navigation.
        format!(
            "delay 0.1\n{LOAD_WAIT}\nif (count of tabs of targetWindow) is not 1 then error \"Safari session layout changed\"\nif URL of targetTab is not {} then do JavaScript {} in targetTab",
            quote(&session.url),
            quote(&marker_script(&session.token))
        )
    } else {
        String::new()
    };
    let identity_check = format!(
        "String(window[{MARKER:?}]==={})",
        serde_json::to_string(&session.token)?
    );
    let source = safari(&format!(
        "{target}\nset response to do JavaScript {} in targetTab\n{poll}\n{navigation}\nif (count of tabs of targetWindow) is not 1 then error \"Safari session layout changed during action; create new_tab to recover\"\nif (do JavaScript {} in targetTab) is not \"true\" then error \"Safari session document changed during action, including same-URL reload; create new_tab to recover\"\nreturn response & linefeed & (URL of targetTab)",
        quote(&js),
        quote(&identity_check)
    ));
    let value = run(None, &source, timeout).await?;
    let (response, actual_url) = value
        .rsplit_once('\n')
        .context("Safari omitted action URL receipt")?;
    let result = serde_json::from_str(response).context("Safari returned a non-JSON result")?;
    owned.insert(
        id,
        Session {
            owner: session.owner,
            url: actual_url.into(),
            token: session.token,
            pending_navigation: None,
        },
    );
    Ok(result)
}

fn action_script(action: &str, params: &Value) -> Result<String> {
    let mut p = params.clone();
    p["action"] = json!(action);
    Ok(format!(
        "JSON.stringify((()=>{{const p={};const e=p.selector?document.querySelector(p.selector):document.activeElement;const required=()=>{{if(!e)throw Error('Target not found');return e}};const selector=(t)=>{{if(t.id)return '#'+CSS.escape(t.id);const a=[];while(t&&t.nodeType===1){{let n=1;let s=t;while((s=s.previousElementSibling))if(s.tagName===t.tagName)n++;a.unshift(t.tagName.toLowerCase()+':nth-of-type('+n+')');t=t.parentElement;}}return a.join(' > ');}};const items=()=>Array.from(document.querySelectorAll('a,button,input,select,textarea,[role=button]')).map(t=>({{selector:selector(t),tag:t.tagName,text:(t.type==='password'||/password|one-time-code/i.test(t.autocomplete||''))?'[redacted]':(t.innerText||t.value||'')}}));let result;switch(p.action){{\n{}\n}}return result;}})())",
        serde_json::to_string(&p)?,
        ACTIONS
    ))
}
const ACTIONS: &str = r#"
case 'getContent': {let content=p.format==='html'?document.documentElement.outerHTML:p.format==='title'?document.title:(document.body?.innerText||'');if(p.format==='annotated')content+='\n\n'+items().map(t=>'['+t.selector+'] '+t.tag+' '+t.text).join('\n');result={content,url:location.href,title:document.title};break;}
case 'getInteractables': result={elements:items()};break;
case 'evaluate': result={result:(new Function(p.script))()};break;
case 'click': {let t=p.selector?e:null;if(p.text&&!p.selector)t=Array.from(document.querySelectorAll('a,button,[role=button]')).find(x=>x.innerText===p.text);if(!t&&p.x!=null&&p.y!=null)t=document.elementFromPoint(p.x,p.y);if(!t)throw Error('Click target not found');t.click();result={clicked:true};break;}
case 'type': {const t=required();t.focus();const setter=Object.getOwnPropertyDescriptor(t instanceof HTMLTextAreaElement?HTMLTextAreaElement.prototype:HTMLInputElement.prototype,'value')?.set;if(!setter)throw Error('Type requires an input or textarea');setter.call(t,(p.clear?'':t.value)+p.text);t.dispatchEvent(new Event('input',{bubbles:true}));t.dispatchEvent(new Event('change',{bubbles:true}));if(p.submit)t.form?.requestSubmit();result={typed:true};break;}
case 'fillForm': for(const f of p.fields){const t=document.querySelector(f.selector);if(!t)throw Error('Field not found: '+f.selector);if(f.checked!=null){if(!(t instanceof HTMLInputElement)||!['checkbox','radio'].includes(t.type))throw Error('checked requires checkbox or radio');t.checked=f.checked;}else {const proto=t instanceof HTMLSelectElement?HTMLSelectElement.prototype:t instanceof HTMLTextAreaElement?HTMLTextAreaElement.prototype:HTMLInputElement.prototype;const setter=Object.getOwnPropertyDescriptor(proto,'value')?.set;if(!setter)throw Error('Unsupported field');setter.call(t,f.value);if(t instanceof HTMLSelectElement&&t.value!==f.value)throw Error('Option value not found');}t.dispatchEvent(new Event('input',{bubbles:true}));t.dispatchEvent(new Event('change',{bubbles:true}));}result={filled:true};break;
case 'waitFor': {const found=(!p.selector||!!e)&&(!(p.contains||p.text)||(document.body?.innerText||'').includes(p.contains||p.text));result={found};break;}
case 'scroll': if(p.selector)required().scrollIntoView();else if(p.scrollTo)window.scrollTo(p.scrollTo.x||0,p.scrollTo.y||0);else if(p.position==='top')window.scrollTo(0,0);else if(p.position==='bottom')window.scrollTo(0,document.body.scrollHeight);else window.scrollBy(p.x||0,p.y||0);result={scrolled:true,x:scrollX,y:scrollY};break;
"#;

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn non_waiting_open_and_navigation_bind_the_new_document_before_page_work() {
        use std::{cell::RefCell, rc::Rc};
        let calls = Rc::new(RefCell::new(Vec::<String>::new()));
        let captured = calls.clone();
        let mut current_url = "https://slow.example/".to_owned();
        let stub: ScriptStub = Box::new(move |language, source| {
            captured.borrow_mut().push(source.to_owned());
            if language == Some("JavaScript") {
                return Ok("0".into());
            }
            if source.contains("make new document") {
                let begin = source.find("about:blank#jcode-safari-").unwrap();
                let bootstrap = source[begin..].split('"').next().unwrap();
                return Ok(format!("9081\n{bootstrap}"));
            }
            if source.contains("set URL of targetTab") {
                anyhow::ensure!(
                    !source.contains(LOAD_WAIT),
                    "non-waiting caller appended the full load loop"
                );
                if source.contains("https://second.example/") {
                    current_url = "https://second.example/".into();
                }
                return Ok(current_url.clone());
            }
            if source.contains("bound:") {
                anyhow::ensure!(source.contains("count of tabs of targetWindow"));
                return Ok(format!(
                    "{{\"bound\":true,\"url\":{}}}\n{current_url}",
                    json!(current_url)
                ));
            }
            Ok(format!("{{\"found\":true}}\n{current_url}"))
        });
        let result = SCRIPT_STUB
            .scope(RefCell::new(stub), async {
                let opened = request_for(
                    "wait-false-owner",
                    "newSession",
                    json!({"url":"https://slow.example/","wait":false}),
                )
                .await?;
                assert_eq!(opened["tabId"], 9081);
                assert_eq!(opened["pending"], true);
                assert!(
                    !calls
                        .borrow()
                        .iter()
                        .any(|source| source.contains(LOAD_WAIT))
                );
                let waited = request_for(
                    "wait-false-owner",
                    "waitFor",
                    json!({"tabId":9081,"selector":"#ready","timeoutMs":1000}),
                )
                .await?;
                assert_eq!(waited["found"], true);
                let moved = request_for(
                    "wait-false-owner",
                    "navigate",
                    json!({"tabId":9081,"url":"https://second.example/","wait":false}),
                )
                .await?;
                assert_eq!(moved["pending"], true);
                let before = calls.borrow().len();
                let foreign = request_for("other-owner", "getContent", json!({"tabId":9081}))
                    .await
                    .unwrap_err();
                assert!(foreign.to_string().contains("another Jcode session"));
                assert_eq!(calls.borrow().len(), before);
                let waited = request_for(
                    "wait-false-owner",
                    "waitFor",
                    json!({"tabId":9081,"selector":"#ready","timeoutMs":1000}),
                )
                .await?;
                assert_eq!(waited["found"], true);
                Ok::<_, anyhow::Error>(())
            })
            .await;
        sessions().lock().await.remove(&9081);
        result.unwrap();
    }

    #[tokio::test]
    async fn rejected_navigation_cannot_adopt_or_close_the_replacement_document() {
        use std::{cell::RefCell, rc::Rc};
        let id = 9094;
        sessions().lock().await.insert(
            id,
            Session {
                owner: "rejected-navigation-owner".into(),
                url: "https://owned.example/".into(),
                token: "owned-token".into(),
                pending_navigation: None,
            },
        );
        let adoption_attempts = Rc::new(RefCell::new(0));
        let captured = adoption_attempts.clone();
        let mut adopted = false;
        let stub: ScriptStub = Box::new(move |language, source| {
            if language == Some("JavaScript") {
                return Ok("0".into());
            }
            if source.contains("set URL of targetTab") {
                anyhow::bail!("Safari session URL changed before navigation");
            }
            if source.contains("bound:") {
                *captured.borrow_mut() += 1;
                adopted = true;
                return Ok("{\"bound\":true,\"url\":\"https://replacement.example/\"}\nhttps://replacement.example/".into());
            }
            if !adopted {
                anyhow::bail!("Safari session URL changed; refusing stale handle");
            }
            Ok(if source.contains("close targetWindow") {
                String::new()
            } else {
                "{\"content\":\"replacement document\"}\nhttps://replacement.example/".into()
            })
        });
        let (navigation, read, close) = SCRIPT_STUB
            .scope(RefCell::new(stub), async {
                let navigation = request_for(
                    "rejected-navigation-owner",
                    "navigate",
                    json!({
                        "tabId":id,"url":"https://requested.example/","wait":false
                    }),
                )
                .await;
                let read = request_for(
                    "rejected-navigation-owner",
                    "getContent",
                    json!({"tabId":id}),
                )
                .await;
                let close =
                    request_for("rejected-navigation-owner", "closeTab", json!({"tabId":id})).await;
                (navigation, read, close)
            })
            .await;
        sessions().lock().await.remove(&id);
        assert!(
            navigation
                .unwrap_err()
                .to_string()
                .contains("before navigation")
        );
        assert!(
            read.is_err(),
            "refused navigation authorized a replacement read: {read:?}"
        );
        assert!(
            close.is_err(),
            "refused navigation authorized closing a replacement: {close:?}"
        );
        assert_eq!(*adoption_attempts.borrow(), 0);
    }

    #[test]
    fn only_waiting_navigation_runs_the_bounded_load_loop() {
        let session = Session {
            owner: "wait-owner".into(),
            url: "https://old.example/".into(),
            token: "token".into(),
            pending_navigation: None,
        };
        let target = target_script(9091, &session);
        let waiting = navigation_script(&target, "https://next.example/", "token", true);
        assert!(waiting.contains(LOAD_WAIT));
        let nowait = navigation_script(&target, "https://next.example/", "token", false);
        assert!(!nowait.contains(LOAD_WAIT));
        let after_dispatch = nowait.split_once("set URL of targetTab").unwrap().1;
        assert!(
            !after_dispatch.contains("do JavaScript"),
            "must not mark the previous document"
        );
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn pending_document_receipt_rejects_the_old_document_and_recovers_cancelled_binding() {
        let session = Session {
            owner: "nonce-owner".into(),
            url: "https://same.example/".into(),
            token: "owned-token".into(),
            pending_navigation: None,
        };
        let js = pending_navigation_js(&session, "fresh-navigation-nonce");
        let source = format!(
            "var window={{}};var location={{href:'https://same.example/'}};var document={{URL:location.href}};window[{marker}]='owned-token';const js={js};let old=JSON.parse(eval(js));if(old.bound)throw Error('old document was adopted');window={{}};let fresh=JSON.parse(eval(js));if(!fresh.bound||window[{marker}]!=='owned-token')throw Error('new document missing ownership');let retry=JSON.parse(eval(js));if(!retry.bound)throw Error('cancelled binding could not recover');window={{}};window[{marker}]='foreign-token';let refused=false;try{{eval(js)}}catch(e){{refused=String(e).includes('collision')}}if(!refused)throw Error('foreign document marker overwritten');'ok'",
            marker = json!(MARKER),
            js = json!(js)
        );
        assert_eq!(run(Some("JavaScript"), &source, 1500).await.unwrap(), "ok");
    }

    #[tokio::test]
    async fn expired_pending_navigation_is_rejected_before_browser_access() {
        let id = 9092;
        sessions().lock().await.insert(
            id,
            Session {
                owner: "expired-owner".into(),
                url: "https://old.example/".into(),
                token: "owned-token".into(),
                pending_navigation: Some((
                    "nonce".into(),
                    Instant::now() - Duration::from_secs(31),
                )),
            },
        );
        let stub: ScriptStub = Box::new(|_, _| anyhow::bail!("unexpected browser access"));
        let error = SCRIPT_STUB
            .scope(
                std::cell::RefCell::new(stub),
                request_for("expired-owner", "getContent", json!({"tabId":id})),
            )
            .await
            .unwrap_err();
        sessions().lock().await.remove(&id);
        assert!(error.to_string().contains("expired"), "{error}");
    }

    #[tokio::test]
    async fn pending_navigation_requires_matching_document_and_native_urls_before_page_work() {
        use std::{cell::RefCell, rc::Rc};
        let id = 9093;
        sessions().lock().await.insert(
            id,
            Session {
                owner: "url-owner".into(),
                url: "https://old.example/".into(),
                token: "owned-token".into(),
                pending_navigation: Some(("nonce".into(), Instant::now())),
            },
        );
        let actions = Rc::new(RefCell::new(0));
        let captured = actions.clone();
        let stub: ScriptStub = Box::new(move |language, source| {
            if language == Some("JavaScript") {
                return Ok("0".into());
            }
            *captured.borrow_mut() += 1;
            anyhow::ensure!(
                source.contains("bound:"),
                "unattested page action dispatched"
            );
            Ok("{\"bound\":true,\"url\":\"https://document.example/\"}\nhttps://different-native.example/".into())
        });
        let error = SCRIPT_STUB
            .scope(
                RefCell::new(stub),
                request_for("url-owner", "getContent", json!({"tabId":id})),
            )
            .await
            .unwrap_err();
        sessions().lock().await.remove(&id);
        assert!(error.to_string().contains("document changed"), "{error}");
        assert_eq!(*actions.borrow(), 1);
    }

    #[test]
    fn readiness_uses_exact_string_not_numeric_rendering() {
        assert!(readiness_probe_response("jcode-safari-ready"));
        for value in ["1", "1.0", "no_document", "", "jcode-safari-ready-fake"] {
            assert!(!readiness_probe_response(value));
        }
    }
    #[tokio::test]
    async fn foreign_session_handles_are_rejected_before_permission_or_browser_access() {
        let id = -987654321;
        sessions().lock().await.insert(
            id,
            Session {
                owner: "owner-regression".into(),
                url: "https://example.com/".into(),
                token: "test-only".into(),
                pending_navigation: None,
            },
        );
        for action in [
            "evaluate",
            "click",
            "navigate",
            "closeTab",
            "setActiveTab",
            "getContent",
        ] {
            let error = request_for(
                "intruder-regression",
                action,
                json!({"tabId":id,"url":"https://example.com/"}),
            )
            .await
            .unwrap_err();
            assert!(
                error.to_string().contains("another Jcode session"),
                "{action}: {error}"
            );
        }
        {
            let owned = sessions().lock().await;
            assert!(owned_session(&owned, "owner-regression", id).is_ok());
        }
        sessions().lock().await.remove(&id);
    }

    #[tokio::test]
    async fn missing_session_identity_is_rejected_before_browser_access() {
        for owner in ["", " "] {
            for action in ["newSession", "listTabs", "click", "evaluate"] {
                assert!(
                    request_for(owner, action, json!({}))
                        .await
                        .unwrap_err()
                        .to_string()
                        .contains("require a Jcode session identity")
                );
            }
        }
    }

    #[test]
    fn tab_lists_expose_only_callers_owned_handles() {
        let owned = HashMap::from([
            (
                1,
                Session {
                    owner: "one".into(),
                    url: "https://one.example/".into(),
                    token: "one".into(),
                    pending_navigation: None,
                },
            ),
            (
                2,
                Session {
                    owner: "two".into(),
                    url: "https://two.example/".into(),
                    token: "two".into(),
                    pending_navigation: None,
                },
            ),
        ]);
        let listed = own_tabs(&owned, "one", &[1, 2, 3]);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0]["tabId"], 1);
        assert!(own_tabs(&owned, "unknown", &[1, 2, 3]).is_empty());
    }
    #[test]
    fn quotes_script_literals() {
        assert_eq!(quote("a\"\\\nb"), "\"a\\\"\\\\\\nb\"");
    }
    #[test]
    fn navigation_rejects_script_and_control_inputs() {
        assert!(valid_url("javascript:alert(1)").is_err());
        assert!(valid_url("https://example.com/\n").is_err());
        assert!(valid_url("https://example.com/\"hi").is_ok());
    }
    #[tokio::test]
    async fn unsupported_actions_are_explicit() {
        assert!(
            request_for("test-owner", "screenshot", json!({}))
                .await
                .unwrap_err()
                .to_string()
                .contains("does not support")
        );
    }
    #[tokio::test]
    async fn frame_targeting_is_not_ignored() {
        assert!(
            request_for("test-owner", "click", json!({"frameId":1}))
                .await
                .unwrap_err()
                .to_string()
                .contains("top frame")
        );
    }
    #[test]
    fn status_never_requests_consent_but_setup_can() {
        assert!(permission_script(false).ends_with("false);"));
        assert!(permission_script(true).ends_with("true);"));
    }
    #[test]
    fn owned_targets_never_fall_back_to_tab_indices() {
        let source = target_script(
            123,
            &Session {
                owner: "test-owner".into(),
                url: "https://example.com/".into(),
                token: "owned-token".into(),
                pending_navigation: None,
            },
        );
        assert!(source.contains("window id 123"));
        assert!(source.contains("layout changed"));
        assert!(source.contains("document changed"));
        assert!(source.contains("URL changed"));
        assert!(!source.contains("front window"));
        assert!(!source.contains("tab 123"));
    }
    #[test]
    fn creation_uses_new_window_set_difference() {
        let source = create_script("about:blank#test-nonce", "test-token");
        assert!(source.contains("previousIDs"));
        assert!(source.contains("count of candidates"));
        assert!(source.contains("set currentIDs to id of every window"));
        assert!(source.contains("set nativeID to contents of candidateID"));
        assert!(source.contains("set end of candidates to nativeID"));
        assert!(source.contains("set targetWindow to window id targetID"));
        assert!(!source.contains("repeat with w in windows"));
        assert!(!source.contains("set end of candidates to w"));
        assert!(!source.contains("front window"));
        let url_guard = source.find("if URL of targetTab is not").unwrap();
        let stamp = source.find("Object.defineProperty").unwrap();
        assert!(url_guard < stamp);
        assert!(source.contains("about:blank#test-nonce"));
    }
    #[test]
    fn failed_creation_cleanup_requires_token_not_url_equality() {
        let source = cleanup_script(123, "expected-token");
        assert!(source.contains("layout changed"));
        assert!(source.contains("ownership unverified"));
        assert!(source.find("do JavaScript").unwrap() < source.find("close targetWindow").unwrap());
        assert!(source.contains("expected-token"));
        assert!(!source.contains("URL of"));
    }
    #[test]
    fn dynamic_scripts_are_json_encoded() {
        let source = action_script("evaluate", &json!({"script":"return '\";\\n';"})).unwrap();
        assert!(source.contains("\\\""));
        assert!(source.contains("\\\\n"));
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn subprocess_timeout_is_bounded() {
        let started = std::time::Instant::now();
        let error = run(None, "delay 5", 100).await.unwrap_err();
        assert!(error.to_string().contains("timed out"));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn generated_javascript_parses_without_a_browser() {
        let js = action_script("evaluate", &json!({"script":"return 1;"})).unwrap();
        let source = format!(
            "new Function({}); 'ok'",
            serde_json::to_string(&js).unwrap()
        );
        assert_eq!(run(Some("JavaScript"), &source, 1500).await.unwrap(), "ok");
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn control_annotations_redact_password_and_otp_values() {
        let fixture = "var CSS={escape:function(x){return x;}};var document={activeElement:null,querySelectorAll:function(){return [{id:'password',tagName:'INPUT',type:'password',autocomplete:'',value:'password-sentinel'},{id:'otp',tagName:'INPUT',type:'text',autocomplete:'one-time-code',value:'otp-sentinel'},{id:'name',tagName:'INPUT',type:'text',autocomplete:'off',value:'public-name'}];}};";
        let source = format!(
            "{fixture}{}",
            action_script("getInteractables", &json!({})).unwrap()
        );
        let output = run(Some("JavaScript"), &source, 1500).await.unwrap();
        assert!(!output.contains("password-sentinel"));
        assert!(!output.contains("otp-sentinel"));
        let output: Value = serde_json::from_str(&output).unwrap();
        let expected: Value =
            serde_json::from_str(include_str!("../testdata/browser_safari_controls.json")).unwrap();
        assert_eq!(output, expected["filled"]);
        let empty = format!(
            "var document={{activeElement:null,querySelectorAll:function(){{return [];}}}};{}",
            action_script("getInteractables", &json!({})).unwrap()
        );
        let output: Value =
            serde_json::from_str(&run(Some("JavaScript"), &empty, 1500).await.unwrap()).unwrap();
        assert_eq!(output, expected["empty"]);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn generated_applescript_compiles_without_execution() {
        let dir = tempfile::tempdir().unwrap();
        let target = target_script(
            123,
            &Session {
                owner: "test-owner".into(),
                url: "https://example.com/\"quoted".into(),
                token: "token".into(),
                pending_navigation: None,
            },
        );
        let samples = [
            create_script("about:blank#test-nonce", "test-token"),
            safari(&format!("{target}\n{LOAD_WAIT}\nreturn \"ok\"")),
            cleanup_script(123, "test-token"),
        ];
        for (index, source) in samples.iter().enumerate() {
            let path = dir.path().join(format!("{index}.applescript"));
            tokio::fs::write(&path, source).await.unwrap();
            let mut command = tokio::process::Command::new("/usr/bin/osacompile");
            command
                .arg("-o")
                .arg(dir.path().join(format!("{index}.scpt")))
                .arg(path)
                .kill_on_drop(true);
            let output = tokio::time::timeout(Duration::from_secs(3), command.output())
                .await
                .unwrap()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}
