use clap::{Arg, ArgAction, ArgMatches, Command};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
use ting_client::endpoints::{
    self, ACCOUNTS_BACKEND, APPS_PAGES, Endpoint, Saved, TING_BACKEND, TING_PAGES,
};
use ting_client::*;
mod service;
fn a(name: &'static str) -> Arg {
    Arg::new(name).long(name).value_name(name.to_uppercase())
}
fn flag(name: &'static str) -> Arg {
    a(name).action(ArgAction::SetTrue)
}
fn arg(name: &'static str) -> Arg {
    Arg::new(name)
}
fn address(endpoint: &Endpoint) -> Arg {
    Arg::new(endpoint.name)
        .long(endpoint.name)
        .value_name("URL")
        .global(true)
        .help(format!(
            "Overrides {}, then the saved setting, then {}",
            endpoint.env, endpoint.default
        ))
}
fn setting() -> Arg {
    arg("name")
        .required(true)
        .value_parser(endpoints::ALL.map(|endpoint| endpoint.name))
}
fn command(name: &'static str, about: &'static str) -> Command {
    Command::new(name).about(about).after_help(
        "Global options: --ting-backend-url URL --accounts-backend-url URL --json\nSee also: ting docs, ting COMMAND --help",
    )
}
fn group(name: &'static str, about: &'static str) -> Command {
    command(name, about)
        .subcommand_required(true)
        .arg_required_else_help(true)
}
fn page(c: Command) -> Command {
    c.arg(a("limit").value_parser(clap::value_parser!(u64).range(1..=100)))
        .arg(a("cursor"))
}
fn app(c: Command) -> Command {
    c.arg(a("app"))
}
fn filters(c: Command) -> Command {
    app(c)
        .arg(a("type"))
        .arg(a("read").value_parser(["true", "false"]))
}
fn proof(c: Command, delegated: bool) -> Command {
    c.arg(a("write-request").conflicts_with_all([
        "request-file",
        "app-token-stdin",
        "app-token-file",
    ]))
    .arg(a("request-file"))
    .arg(
        flag("app-token-stdin")
            .conflicts_with("app-token-file")
            .help(if delegated {
                "Read the recipient's delegated Silicon Accounts app token from stdin"
            } else {
                "Read a scoped Silicon Accounts app token from stdin"
            }),
    )
    .arg(a("app-token-file").help("Read a scoped Silicon Accounts app token from a private file"))
}
fn prefs(c: Command) -> Command {
    app(c)
        .arg(a("type"))
        .arg(a("from").conflicts_with_all(["app", "type"]))
}
fn cli() -> Command {
    Command::new("ting").about("Durable notifications for carbons and silicons.").disable_version_flag(true)
 .arg(flag("json").global(true)).arg(address(&TING_BACKEND)).arg(address(&ACCOUNTS_BACKEND)).arg(flag("version").global(true))
 .after_help("Receive: ting login --token-stdin → ting webhook http://localhost:8080/ting\nSend: ting send --type dm.messageReceived --for si:recipient --key KEY --data '{}' --write-request send.json\nRegister the recipient once with an delegated Accounts token, then send with an app token: ting send --request-file send.json --app-token-stdin\nAll commands support --help. Documentation: ting docs")
 .subcommand(command("accounts","Show Ting Silicon Accounts integration"))
 .subcommand(group("config","Show or change the addresses Ting uses; ting-server on this account reads them too").subcommand(command("list","Show every address and where it was chosen")).subcommand(command("get","Show one address").arg(setting())).subcommand(command("set","Save an address").arg(setting()).arg(arg("url").required(true))).subcommand(command("unset","Go back to the default address").arg(setting())))
 .subcommand(command("docs","Read bundled documentation offline").arg(a("topic").value_parser(["usage","development"]).default_value("usage")))
 .subcommand(command("login","Sign in with a Silicon Accounts short-lived token").arg(arg("token").conflicts_with_all(["token-stdin","slt"])).arg(a("slt").conflicts_with("token-stdin")).arg(flag("token-stdin")).arg(flag("recover").conflicts_with_all(["token","slt","token-stdin"])).subcommand(command("status","Check this profile's saved session")))
 .subcommand(command("logout","Revoke this profile's session and stop its local forwarding"))
 .subcommand(group("apps","Inspect Silicon Apps applications").subcommand(page(command("list","List visible applications"))))
 .subcommand(group("types","Manage application notification types").subcommand(page(app(command("list","List application types")).mut_arg("app",|a|a.required(true)))).subcommand(app(command("register","Register a notification type")).arg(a("type").required(true)).arg(a("description").required(true)).arg(a("schema").required(true).help("JSON Schema object or boolean, or @path to a JSON file")).arg(flag("app-token-stdin").conflicts_with("app-token-file").help("Register with a types.manage App verification proof from stdin")).arg(a("app-token-file").help("Register with a types.manage App verification proof from a private file"))).subcommand(app(command("update","Update a type description or schema")).arg(a("type").required(true)).arg(a("description")).arg(a("schema"))))
 .subcommand(group("subscriptions","Manage permission to receive from an application").subcommand(proof(app(command("register","Prepare or execute a recipient-approved subscription registration")).arg(a("for")),true)).subcommand(proof(page(app(command("list","List recipient grants or prepare an app query")).arg(a("for"))),false)).subcommand(proof(app(command("revoke","Revoke a grant as recipient or authorized app")).arg(arg("id")),false)).subcommand(command("allow","Switch an app on again that you had switched off").arg(arg("id").required(true))).subcommand(command("required-delivery","Inspect or opt in to required automation delivery").arg(arg("id").required(true)).arg(a("enabled").value_parser(["true","false"]))))
 .subcommand(proof(command("send","Prepare or submit one independently authorized notification").arg(a("type")).arg(a("for")).arg(a("from")).arg(a("session-id")).arg(a("key")).arg(a("data")).arg(a("metadata")).arg(a("delivery").value_parser(["required"])).arg(a("transport").value_parser(["http","websocket"]).default_value("http")),false))
 .subcommand(group("sent","Inspect and update application sent history using a Silicon Accounts app token").subcommand(proof(page(filters(command("list","Prepare or execute a sent query")).arg(a("for"))),false)).subcommand(proof(app(command("get","Prepare or execute a full sent-record query")).arg(arg("id")).arg(a("deliveries-cursor")),false)).subcommands(["mark-read","mark-unread"].map(|name|proof(app(command(name,"Prepare or execute a read-state change for this app's sent tings")).arg(arg("ids").num_args(1..=100)).arg(a("key").help("Unique operation key; use a new key for each new state change")),false))))
 .subcommand(group("inbox","Read durable recipient notification history").subcommand(page(filters(command("list","List one page; reading output does not mark it read")).arg(flag("silent").conflicts_with("all")).arg(flag("all")))).subcommand(command("get","Get a full ting without marking it read").arg(arg("id").required(true))).subcommand(command("mark-read","Mark explicitly viewed tings as read").arg(arg("ids").required(true).num_args(1..=100))))
 .subcommand(group("preferences","Control notification preferences").subcommand(page(prefs(command("list","List explicit overrides")).arg(a("mode").value_parser(["allowed","silent","blocked"])))).subcommand(prefs(command("set","Set an app, type or sender preference")).arg(a("mode").required(true).value_parser(["allowed","silent","blocked"]))).subcommand(prefs(command("reset","Remove exactly one preference override"))))
 .subcommand(group("silent-schedule","Configure the daily silent digest").subcommand(command("get","Show the current schedule")).subcommand(command("set","Change the digest time or turn it off").arg(a("enabled").value_parser(["true","false"])).arg(a("time").help("Daily local time, HH:MM")).arg(a("timezone").help("IANA time zone, such as Asia/Kolkata"))))
 .subcommand(group("sessions","Inspect active receiver sessions").subcommand(page(command("list","List this account's active receiver sessions"))))
 .subcommand(command("listen","Receive tings in this terminal until interrupted").arg(a("app").action(ArgAction::Append).help("Allow this app for an anonymous session; repeat for more apps")).arg(flag("anonymous").help("Create a receiver without attaching the saved identity")))
 .subcommand(command("webhook","Attach a local destination; URLs and secrets stay on this system").arg(arg("url")).arg(a("id")).arg(flag("secret-stdin").conflicts_with("clear-secret")).arg(flag("clear-secret").requires("id")).arg(a("health-url").conflicts_with("clear-health-url")).arg(flag("clear-health-url").requires("id")).arg(flag("takeover").requires("id")).subcommand(page(command("list","List registrations with this system's local destinations"))))
 .subcommand(command("unhook","Detach one destination while retaining its stable ID and pending history").arg(arg("id").required(true)))
 .subcommand(group("daemon","Start or inspect the local Ting receiver").subcommand(command("start","Start the local receiver if it is not running; needs no login")).subcommand(command("status","Report status without starting the daemon")).subcommand(command("reconnect","Resume this identity's attached or paused hooks for this account")))
}
fn s<'a>(m: &'a ArgMatches, k: &str) -> Option<&'a str> {
    m.try_get_one::<String>(k)
        .ok()
        .flatten()
        .map(String::as_str)
}
fn b(m: &ArgMatches, k: &str) -> bool {
    m.try_get_one::<bool>(k)
        .ok()
        .flatten()
        .copied()
        .unwrap_or(false)
}
fn required<'a>(m: &'a ArgMatches, k: &str) -> Result<&'a str> {
    let value = s(m, k).ok_or_else(|| Error::input(format!("{k} is required.")))?;
    if ["id", "app", "type", "for", "key", "url"].contains(&k) {
        nonempty(value, k)?;
    }
    Ok(value)
}

fn limit(m: &ArgMatches) -> u64 {
    m.try_get_one::<u64>("limit")
        .ok()
        .flatten()
        .copied()
        .unwrap_or(50)
}
fn list_query(m: &ArgMatches, extra: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut q = vec![("limit".into(), limit(m).to_string())];
    for (arg, field) in extra.iter().copied().chain([("cursor", "cursor")]) {
        if let Some(v) = s(m, arg) {
            q.push((field.into(), v.into()))
        }
    }
    q
}
/// Where a command goes: the Ting backend it calls, and the Silicon Accounts its tokens come from.
struct Target {
    ting: String,
    accounts: String,
}
impl Target {
    fn new(root: &ArgMatches) -> Result<Self> {
        endpoints::refuse_removed_names()?;
        let saved = Saved::load()?;
        let choose = |endpoint: &Endpoint| endpoint.resolve(s(root, endpoint.name), &saved);
        Ok(Self {
            ting: choose(&TING_BACKEND)?.url,
            accounts: choose(&ACCOUNTS_BACKEND)?.url,
        })
    }
    /// Stops an Accounts token before it reaches a Ting backend that uses another Accounts.
    /// The two defaults are known to belong together, so they need no extra request.
    async fn check_accounts(&self, client: &Client) -> Result<()> {
        if self.ting == TING_BACKEND.default && self.accounts == ACCOUNTS_BACKEND.default {
            return Ok(());
        }
        let info = client.json("GET", "/v1/accounts", None, None).await?;
        match info["accounts_backend_url"].as_str() {
            Some(used) if used == self.accounts => Ok(()),
            used => Err(Error::new(
                "accounts_mismatch",
                format!(
                    "The Ting backend {} uses {}, not {}. Your token was not sent.",
                    self.ting,
                    used.unwrap_or("an unknown Silicon Accounts"),
                    self.accounts
                ),
                "Set accounts-backend-url to the Accounts that backend uses, or set ting-backend-url to a Ting that runs with yours. See ting config --help.",
                false,
            )),
        }
    }
}
/// This account's private files, with its sign-in limited to the chosen Accounts.
struct Local {
    profile: Profile,
    accounts: String,
}
impl std::ops::Deref for Local {
    type Target = Profile;
    fn deref(&self) -> &Profile {
        &self.profile
    }
}
impl Local {
    fn session(&self, origin: &str) -> Result<Session> {
        self.profile.session_from(origin, &self.accounts)
    }
}
fn config(root: &ArgMatches, m: &ArgMatches) -> Result<Value> {
    let (sub, m) = m.subcommand().unwrap();
    let mut saved = Saved::load()?;
    let show = |endpoint: &Endpoint, saved: &Saved| -> Result<Value> {
        let address = endpoint.resolve(s(root, endpoint.name), saved)?;
        Ok(
            json!({"name":endpoint.name,"url":address.url,"source":address.source,"environment":endpoint.env,"default":endpoint.default}),
        )
    };
    if sub == "list" {
        let items = endpoints::ALL
            .into_iter()
            .map(|endpoint| show(endpoint, &saved))
            .collect::<Result<Vec<_>>>()?;
        return Ok(json!({"items":items}));
    }
    let endpoint = Endpoint::named(required(m, "name")?)
        .ok_or_else(|| Error::input("Unknown address name."))?;
    if sub != "get" {
        let profile = Profile::current()?;
        let _lock = profile.lock()?;
        saved = Saved::load()?;
        if sub == "set" {
            saved.set(endpoint, required(m, "url")?)?;
        } else {
            saved.unset(endpoint);
        }
        profile.save(Saved::FILE, &saved.to_value())?;
    }
    show(endpoint, &saved)
}
async fn recipient(
    client: &Client,
    profile: &Local,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> Result<Value> {
    let session = profile.session(&client.origin)?;
    client.json(method, path, body, Some(&session.token)).await
}
fn proof_mode(m: &ArgMatches) -> bool {
    ["write-request", "request-file", "app-token-file"]
        .iter()
        .any(|k| s(m, k).is_some())
        || b(m, "app-token-stdin")
}
async fn execute_proof(
    op: ProofOperation,
    m: &ArgMatches,
    root: &ArgMatches,
    sent_read: Option<bool>,
) -> Result<Value> {
    let building = [
        "app",
        "type",
        "for",
        "from",
        "session-id",
        "key",
        "data",
        "metadata",
        "delivery",
        "id",
        "ids",
        "read",
        "cursor",
        "deliveries-cursor",
    ];
    if let Some(file) = s(m, "request-file") {
        if building.iter().any(|k| s(m, k).is_some())
            || m.try_get_one::<u64>("limit").ok().flatten().is_some()
        {
            return Err(Error::input(
                "Request-file execution cannot include body-building flags or positional IDs.",
            ));
        }
        let stdin = b(m, "app-token-stdin");
        let file_secret = s(m, "app-token-file");
        if stdin == file_secret.is_some() {
            return Err(Error::input(
                "Execution requires exactly one app token input: --app-token-stdin or --app-token-file.",
            ));
        }
        let p = Prepared::new(
            op,
            fs::read(file).map_err(|_| Error::input("Could not read request file."))?,
        )?;
        if sent_read.is_some_and(|read| p.value["read"] != read) {
            return Err(Error::input(
                "Request read state must match sent mark-read or mark-unread.",
            ));
        }
        let proof = secret(file_secret)?;
        let target = Target::new(root)?;
        let client = Client::new(&target.ting)?;
        target.check_accounts(&client).await?;
        if op == ProofOperation::Send && s(m, "transport") == Some("websocket") {
            return service::ipc_starting(json!({"op":"send","api_url":target.ting,"proof_token":proof,"body":String::from_utf8(p.body).map_err(|_|Error::input("Request must be UTF-8."))?})).await;
        }
        let mut result = p.execute(&client, &proof).await?;
        if op == ProofOperation::SentList
            && let Some(items) = result["items"].as_array_mut()
        {
            for item in items {
                if let Some(o) = item.as_object_mut() {
                    o.remove("data");
                    o.remove("metadata");
                }
            }
        }
        return Ok(result);
    }
    if b(m, "app-token-stdin") || s(m, "app-token-file").is_some() {
        return Err(Error::input("App token inputs require --request-file."));
    }
    let out = required(m, "write-request")?;
    let mut v = json!({});
    let obj = v.as_object_mut().unwrap();
    for (arg, field) in [
        ("app", "app_id"),
        ("type", "type"),
        ("for", "for"),
        ("from", "from"),
        ("session-id", "session_id"),
        ("key", "key"),
        ("delivery", "delivery"),
        ("id", "id"),
        ("cursor", "cursor"),
        ("deliveries-cursor", "deliveries_cursor"),
    ] {
        if let Some(x) = s(m, arg) {
            obj.insert(field.into(), json!(x));
        }
    }
    if op == ProofOperation::Send {
        obj.insert("data".into(), object_argument(required(m, "data")?)?);
        obj.insert(
            "metadata".into(),
            object_argument(s(m, "metadata").unwrap_or("{}"))?,
        );
    }
    if [ProofOperation::Subscriptions, ProofOperation::SentList].contains(&op) {
        obj.insert("limit".into(), json!(limit(m)));
    }
    if let Some(read) = s(m, "read") {
        obj.insert("read".into(), json!(read == "true"));
    }
    if let Some(read) = sent_read {
        let ids = m
            .get_many::<String>("ids")
            .ok_or_else(|| Error::input("Supply 1 to 100 IDs."))?
            .cloned()
            .collect();
        obj.insert("message_ids".into(), json!(unique_ids(ids)?));
        obj.insert("read".into(), json!(read));
    }
    Prepared::new(op, serde_json::to_vec(&v).unwrap())?.write(Path::new(out))
}
async fn daemon(
    profile: &Local,
    api: &str,
    op: &str,
    mut args: Value,
    start: bool,
) -> Result<Value> {
    let session = profile.session(api)?;
    let o = args.as_object_mut().unwrap();
    o.insert("op".into(), json!(op));
    o.insert("api_url".into(), json!(api));
    o.insert("profile".into(), json!(profile.dir));
    o.insert("session_token".into(), json!(session.token));
    if start {
        service::ipc_starting(args).await
    } else {
        ipc(args).await
    }
}
/// No receiver of this account is reachable, so it holds no local state to update.
fn no_local_daemon(e: &Error) -> bool {
    ["daemon_unavailable", "daemon_identity_mismatch"].contains(&e.code.as_str())
}
async fn run(root: &ArgMatches) -> Result<Value> {
    if b(root, "version") {
        return Ok(json!({"version":env!("CARGO_PKG_VERSION")}));
    }
    let (name, m) = root
        .subcommand()
        .ok_or_else(|| Error::input("Choose a command; run ting --help."))?;
    if name == "docs" {
        let topic = required(m, "topic")?;
        return Ok(
            json!({"topic":topic,"content":if topic=="usage"{include_str!("../docs/cli.md")}else{include_str!("../docs/api.md")} }),
        );
    }
    if name == "config" {
        return config(root, m);
    }
    if name == "accounts" {
        let target = Target::new(root)?;
        let saved = Saved::load()?;
        let page = |endpoint: &Endpoint| endpoint.resolve(None, &saved).map(|address| address.url);
        return Ok(
            json!({"app_id":"ting","ting_backend_url":target.ting,"accounts_backend_url":target.accounts,"apps_url":page(&APPS_PAGES)?,"api_version":"v1","repository_url":option_env!("TING_REPOSITORY_URL").unwrap_or("https://github.com/teamofsilicons/silicon-ting"),"docs_url":format!("{}/docs",page(&TING_PAGES)?),"rust_package":option_env!("TING_RUST_PACKAGE").unwrap_or("silicon-ting-client")}),
        );
    }
    if name == "daemon" && m.subcommand_name() == Some("start") {
        // Needs no login and sends no IPC op; cheap enough for a liveness tick.
        service::ensure_daemon().await?;
        return Ok(json!({"running":true}));
    }
    let profile = Profile::current()?;
    let profile_mutation = name == "logout" || name == "login" && m.subcommand().is_none();
    let _profile_lock = if profile_mutation {
        Some(profile.lock()?)
    } else {
        None
    };
    if name == "send" {
        return execute_proof(ProofOperation::Send, m, root, None).await;
    }
    if name == "sent" {
        let (sub, m) = m.subcommand().unwrap();
        return execute_proof(
            match sub {
                "get" => ProofOperation::SentGet,
                "mark-read" | "mark-unread" => ProofOperation::SentRead,
                _ => ProofOperation::SentList,
            },
            m,
            root,
            ["mark-read", "mark-unread"]
                .contains(&sub)
                .then_some(sub == "mark-read"),
        )
        .await;
    }
    if name == "subscriptions" {
        let (sub, sm) = m.subcommand().unwrap();
        if sub == "register" || proof_mode(sm) {
            return execute_proof(
                match sub {
                    "register" => ProofOperation::Register,
                    "list" => ProofOperation::Subscriptions,
                    _ => ProofOperation::Revoke,
                },
                sm,
                root,
                None,
            )
            .await;
        }
    }
    let target = Target::new(root)?;
    let api = target.ting.clone();
    let client = Client::new(&api)?;
    let profile = Local {
        profile,
        accounts: target.accounts.clone(),
    };
    if name == "login" {
        if m.subcommand_name() == Some("status") {
            let sess = match profile.session(&api) {
                Ok(s) => s,
                Err(e) if e.code == "authentication_required" => {
                    return Ok(json!({"authenticated":false,"id":null}));
                }
                Err(e) => return Err(e),
            };
            return match client.json("GET", "/v1/me", None, Some(&sess.token)).await {
                Ok(v) => Ok(v),
                Err(e)
                    if ["authentication_required", "session_expired"]
                        .contains(&e.code.as_str()) =>
                {
                    Ok(json!({"authenticated":false,"id":null}))
                }
                Err(e) => Err(e),
            };
        }
        let previous_session = profile.read::<Session>("session.json")?;
        let previous = profile.read::<Value>("login-attempt.json")?;
        let slt = match (
            s(m, "slt").or_else(|| s(m, "token")),
            b(m, "token-stdin"),
            b(m, "recover"),
        ) {
            (Some(t), false, false) => {
                nonempty(t, "Token")?;
                t.to_owned()
            }
            (None, true, false) => secret(None)?,
            (None, false, true) => previous
                .as_ref()
                .and_then(|a| a["slt"].as_str())
                .ok_or_else(|| Error::input("This profile has no pending login to recover."))?
                .to_owned(),
            _ => {
                return Err(Error::input(
                    "Supply one login token, --token-stdin, or --recover for a pending attempt.",
                ));
            }
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let attempt = match previous {
            Some(a) => {
                let accounts = a["accounts_backend_url"]
                    .as_str()
                    .unwrap_or(ACCOUNTS_BACKEND.default);
                if a["api_url"] != api || accounts != target.accounts || a["slt"] != slt {
                    return Err(Error::new(
                        "login_attempt_pending",
                        "The previous login attempt has an uncertain outcome.",
                        "Use login --recover with the original Ting and Accounts addresses. A new login cannot cancel the earlier attempt.",
                        false,
                    ));
                }
                a
            }
            None => {
                target.check_accounts(&client).await?;
                let a = json!({"api_url":api,"accounts_backend_url":target.accounts,"slt":slt,"key":uuid::Uuid::new_v4().to_string(),"created":now});
                profile.save("login-attempt.json", &a)?;
                a
            }
        };
        let v = client
            .request(
                "POST",
                "/v1/session",
                Some(serde_json::to_vec(&json!({"slt":slt})).unwrap()),
                None,
                attempt["key"].as_str(),
            )
            .await;
        let v = match v {
            Ok(value) => value,
            Err(error) => {
                if [
                    "invalid_input",
                    "session_expired",
                    "authentication_required",
                    "login_outcome_unknown",
                ]
                .contains(&error.code.as_str())
                {
                    profile.remove("login-attempt.json")?;
                }
                return Err(error);
            }
        };
        let sess = Session {
            api_url: api,
            accounts_backend_url: target.accounts,
            id: v["identity"]["id"]
                .as_str()
                .ok_or_else(Error::network)?
                .into(),
            token: v["session_token"]
                .as_str()
                .ok_or_else(Error::network)?
                .into(),
            uuid: v["identity"]["uuid"].as_str().map(str::to_owned),
            expires_at: v["expires_at"].as_str().map(str::to_owned),
            context: v.get("identity").cloned(),
        };
        if let Some(old) = previous_session
            && let Err(e) = ipc(
                json!({"op":"logout","profile":profile.dir,"api_url":old.api_url,"session_token":old.token}),
            )
            .await
            && !no_local_daemon(&e)
        {
            return Err(e);
        }
        profile.save("session.json", &sess)?;
        profile.remove("login-attempt.json")?;
        return Ok(
            json!({"authenticated":true,"id":sess.id,"uuid":sess.uuid,"expires_at":sess.expires_at}),
        );
    }
    if name == "logout" {
        profile.remove("login-attempt.json")?;
        let sess = match profile.session(&api) {
            Ok(s) => s,
            Err(e) if e.code == "authentication_required" => {
                return Ok(json!({"authenticated":false}));
            }
            Err(e) => return Err(e),
        };
        let local = ipc(
            json!({"op":"logout","profile":profile.dir,"api_url":api,"session_token":sess.token}),
        )
        .await;
        let cleanup = profile.remove("session.json");
        let remote = client
            .json("DELETE", "/v1/session", None, Some(&sess.token))
            .await;
        cleanup?;
        if let Err(e) = local
            && !no_local_daemon(&e)
        {
            return Err(e);
        }
        if let Err(error) = remote
            && !["session_expired", "authentication_required"].contains(&error.code.as_str())
        {
            return Err(error);
        }
        return Ok(json!({"authenticated":false}));
    }
    let base = "/v1";
    match name {
        "apps" => {
            let (_, m) = m.subcommand().unwrap();
            recipient(
                &client,
                &profile,
                "GET",
                &query(&format!("{base}/apps"), &list_query(m, &[])),
                None,
            )
            .await
        }
        "types" => {
            let (sub, m) = m.subcommand().unwrap();
            if sub == "list" {
                return client
                    .json(
                        "GET",
                        &query(
                            &format!("{base}/apps/{}/types", segment(required(m, "app")?)),
                            &list_query(m, &[]),
                        ),
                        None,
                        None,
                    )
                    .await;
            }
            let typ = required(m, "type")?;
            let prefix = type_app(typ)?;
            let app = s(m, "app").unwrap_or(prefix);
            let mut body = json!({});
            if let Some(description) = s(m, "description") {
                if description.trim().is_empty() || description.len() > 1000 {
                    return Err(Error::input(
                        "Description must contain 1 to 1000 UTF-8 bytes.",
                    ));
                }
                body["description"] = description.into();
            }
            if let Some(schema) = s(m, "schema") {
                let bytes = if let Some(path) = schema.strip_prefix('@') {
                    fs::read(path).map_err(|_| Error::input("Could not read schema file."))?
                } else {
                    schema.as_bytes().to_vec()
                };
                let schema = strict_json(&bytes)?;
                if !schema.is_object() && !schema.is_boolean() {
                    return Err(Error::input("Schema must be a JSON object or boolean."));
                }
                body["schema"] = schema;
            }
            if body.as_object().unwrap().is_empty() {
                return Err(Error::input("Supply --description or --schema."));
            }
            let mut path = format!("{base}/apps/{}/types", segment(app));
            if sub == "register" {
                body["type"] = typ.into();
            } else {
                path.push_str(&format!("/{}", segment(typ)));
            }
            if sub == "register" && (b(m, "app-token-stdin") || s(m, "app-token-file").is_some()) {
                let proof = secret(s(m, "app-token-file"))?;
                target.check_accounts(&client).await?;
                return client.json("POST", &path, Some(body), Some(&proof)).await;
            }
            recipient(
                &client,
                &profile,
                if sub == "register" { "POST" } else { "PATCH" },
                &path,
                Some(body),
            )
            .await
        }
        "sessions" => {
            let (_, m) = m.subcommand().unwrap();
            recipient(
                &client,
                &profile,
                "GET",
                &query(&format!("{base}/sessions"), &list_query(m, &[])),
                None,
            )
            .await
        }
        "silent-schedule" => {
            let (sub, m) = m.subcommand().unwrap();
            let mut body = json!({});
            for key in ["time", "timezone"] {
                if let Some(value) = s(m, key) {
                    body[key] = value.into();
                }
            }
            if let Some(value) = s(m, "enabled") {
                body["enabled"] = (value == "true").into();
            }
            if sub == "set" && body.as_object().unwrap().is_empty() {
                return Err(Error::input("Supply --time, --timezone or --enabled."));
            }
            recipient(
                &client,
                &profile,
                if sub == "set" { "PUT" } else { "GET" },
                &format!("{base}/silent-schedule"),
                (sub == "set").then_some(body),
            )
            .await
        }
        "listen" => {
            let session = if b(m, "anonymous") {
                None
            } else {
                match profile.session(&api) {
                    Ok(session) => Some(session),
                    Err(error) if error.code == "authentication_required" => None,
                    Err(error) => return Err(error),
                }
            };
            let apps: Vec<String> = m
                .get_many::<String>("app")
                .map(|values| values.cloned().collect())
                .unwrap_or_default();
            if session.is_some() && !apps.is_empty() {
                return Err(Error::input(
                    "--app registers an anonymous receiver. Use --anonymous, or omit --app to receive from your account's authorized apps.",
                ));
            }
            let mut socket = websocket::WebSocket::connect(&client).await?;
            let registered = socket
                .register(
                    &apps,
                    session.as_ref().map(|session| session.token.as_str()),
                )
                .await?;
            println!("{registered}");
            loop {
                tokio::select! {
                    result = tokio::signal::ctrl_c() => {
                        result.map_err(|_| Error::io())?;
                        break;
                    },
                    event = socket.next_event() => println!("{}", serde_json::to_string(&event?).map_err(|_| Error::io())?),
                }
            }
            Ok(json!({"session_id":socket.session_id(), "closed":true}))
        }
        "subscriptions" => {
            let (sub, m) = m.subcommand().unwrap();
            if sub == "required-delivery" {
                let enabled = s(m, "enabled");
                recipient(
                    &client,
                    &profile,
                    if enabled.is_some() { "PUT" } else { "GET" },
                    &format!(
                        "{base}/subscriptions/{}/required-delivery",
                        segment(required(m, "id")?)
                    ),
                    enabled.map(|value| json!({"enabled": value == "true"})),
                )
                .await
            } else if sub == "allow" {
                recipient(
                    &client,
                    &profile,
                    "PUT",
                    &format!("{base}/subscriptions/{}", segment(required(m, "id")?)),
                    Some(json!({"active": true})),
                )
                .await
            } else if sub == "list" {
                recipient(
                    &client,
                    &profile,
                    "GET",
                    &query(
                        &format!("{base}/subscriptions"),
                        &list_query(m, &[("app", "app_id"), ("for", "for")]),
                    ),
                    None,
                )
                .await
            } else {
                recipient(
                    &client,
                    &profile,
                    "DELETE",
                    &format!("{base}/subscriptions/{}", segment(required(m, "id")?)),
                    None,
                )
                .await
            }
        }
        "inbox" => {
            let (sub, m) = m.subcommand().unwrap();
            match sub {
                "list" => {
                    let mut q =
                        list_query(m, &[("app", "app_id"), ("type", "type"), ("read", "read")]);
                    if !b(m, "all") {
                        q.push(("silent".into(), b(m, "silent").to_string()))
                    }
                    let mut v = recipient(
                        &client,
                        &profile,
                        "GET",
                        &query(&format!("{base}/inbox"), &q),
                        None,
                    )
                    .await?;
                    if let Some(items) = v["items"].as_array_mut() {
                        for item in items {
                            if let Some(o) = item.as_object_mut() {
                                o.remove("data");
                                o.remove("metadata");
                            }
                        }
                    }
                    Ok(v)
                }
                "get" => {
                    recipient(
                        &client,
                        &profile,
                        "GET",
                        &format!("{base}/inbox/{}", segment(required(m, "id")?)),
                        None,
                    )
                    .await
                }
                _ => {
                    let ids = unique_ids(m.get_many::<String>("ids").unwrap().cloned().collect())?;
                    recipient(
                        &client,
                        &profile,
                        "POST",
                        &format!("{base}/inbox/read"),
                        Some(json!({"message_ids":ids})),
                    )
                    .await
                }
            }
        }
        "preferences" => {
            let (sub, m) = m.subcommand().unwrap();
            let mut body = json!({});
            for (arg, field) in [("app", "app_id"), ("type", "type"), ("from", "from")] {
                if let Some(value) = s(m, arg) {
                    body[field] = value.into();
                }
            }
            if let Some(typ) = s(m, "type") {
                let prefix = type_app(typ)?;
                body["app_id"] = s(m, "app").unwrap_or(prefix).into();
            }
            if sub != "list" && body.as_object().unwrap().is_empty() {
                return Err(Error::input("Choose --app, --type or --from."));
            }
            let path = format!("{base}/preferences");
            if sub == "set" {
                body["mode"] = required(m, "mode")?.into();
                recipient(&client, &profile, "PUT", &path, Some(body)).await
            } else {
                let mut q: Vec<(String, String)> = body
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(key, value)| (key.clone(), value.as_str().unwrap().to_owned()))
                    .collect();
                if sub == "list" {
                    q.extend(list_query(m, &[("mode", "mode")]));
                }
                recipient(
                    &client,
                    &profile,
                    if sub == "list" { "GET" } else { "DELETE" },
                    &query(&path, &q),
                    None,
                )
                .await
            }
        }
        "webhook" => {
            if let Some((_, sm)) = m.subcommand() {
                let mut v = recipient(
                    &client,
                    &profile,
                    "GET",
                    &query(&format!("{base}/webhooks"), &list_query(sm, &[])),
                    None,
                )
                .await?;
                let local = daemon(&profile, &api, "destinations", json!({}), false)
                    .await
                    .unwrap_or(json!({}));
                if let Some(items) = v["items"].as_array_mut() {
                    for x in items {
                        let id = x["id"].as_str().unwrap_or("").to_owned();
                        x["url"] = local.get(&id).cloned().unwrap_or(Value::Null);
                        x.as_object_mut().unwrap().remove("receiver_id");
                    }
                }
                return Ok(v);
            }
            let url = required(m, "url")?;
            webhook_url(url)?;
            if let Some(h) = s(m, "health-url") {
                webhook_url(h)?
            }
            let sec = if b(m, "secret-stdin") {
                Some(secret(None)?)
            } else {
                None
            };
            daemon(&profile,&api,"webhook",json!({"url":url,"id":s(m,"id"),"secret":sec,"clear_secret":b(m,"clear-secret"),"health_url":s(m,"health-url"),"clear_health_url":b(m,"clear-health-url"),"takeover":b(m,"takeover")}),true).await
        }
        "unhook" => {
            let id = required(m, "id")?;
            match daemon(&profile, &api, "unhook", json!({"id":id}), false).await {
                Err(e) if no_local_daemon(&e) => {
                    recipient(
                        &client,
                        &profile,
                        "DELETE",
                        &format!("{base}/webhooks/{}", segment(id)),
                        None,
                    )
                    .await
                }
                result => result,
            }
        }
        "daemon" => {
            let (sub, _) = m.subcommand().unwrap();
            let v = daemon(&profile, &api, sub, json!({}), sub == "reconnect").await;
            if sub == "status" {
                match v {
                    Err(e) if e.code == "daemon_unavailable" => {
                        Ok(json!({"running":false,"socket_connected":false,"pending":null}))
                    }
                    x => x,
                }
            } else {
                v
            }
        }
        _ => Err(Error::input("Unsupported command.")),
    }
}
#[tokio::main]
async fn main() {
    let json = std::env::args().any(|s| s == "--json");
    let matches = match cli().try_get_matches() {
        Ok(m) => m,
        Err(e) => {
            if e.use_stderr() {
                if json {
                    eprintln!("{}", Error::input(e.to_string()).envelope())
                } else {
                    eprint!("{e}")
                }
                std::process::exit(2)
            } else {
                print!("{e}");
                return;
            }
        }
    };
    let result = run(&matches).await;
    match result {
        Ok(v) => {
            if !json && v.get("content").is_some() {
                println!("{}", v["content"].as_str().unwrap_or(""))
            } else if json {
                println!("{v}")
            } else {
                println!("{}", serde_json::to_string_pretty(&v).unwrap())
            }
        }
        Err(e) => {
            if json {
                eprintln!("{}", e.envelope())
            } else {
                eprintln!("{e}")
            }
            std::process::exit(if e.code == "invalid_input" { 2 } else { 1 })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_contract_accepts_sessions_schemas_and_modes() {
        cli().debug_assert();
        for args in [
            vec![
                "ting",
                "types",
                "register",
                "--app",
                "silicon-cells",
                "--type",
                "cells.databaseFailing",
                "--description",
                "Database failure",
                "--schema",
                "{}",
                "--app-token-stdin",
            ],
            vec![
                "ting",
                "preferences",
                "set",
                "--app",
                "silicon-cells",
                "--type",
                "cells.databaseFailing",
                "--mode",
                "silent",
            ],
            vec!["ting", "listen", "--anonymous", "--app", "dm"],
            vec![
                "ting",
                "config",
                "set",
                "accounts-backend-url",
                "https://backend.accounts.example.com",
            ],
            vec![
                "ting",
                "login",
                "--token-stdin",
                "--accounts-backend-url",
                "https://backend.accounts.example.com",
            ],
            vec![
                "ting",
                "send",
                "--type",
                "dm.message",
                "--session-id",
                "recv_one",
                "--from",
                "si:alice",
                "--key",
                "one",
                "--data",
                "{}",
                "--write-request",
                "send.json",
            ],
            vec![
                "ting",
                "types",
                "register",
                "--type",
                "dm.message",
                "--description",
                "A message",
                "--schema",
                "{}",
            ],
            vec![
                "ting",
                "preferences",
                "set",
                "--from",
                "si:alice",
                "--mode",
                "blocked",
            ],
            vec![
                "ting",
                "silent-schedule",
                "set",
                "--time",
                "09:00",
                "--timezone",
                "Asia/Kolkata",
            ],
        ] {
            assert!(cli().try_get_matches_from(args).is_ok());
        }
        assert!(
            cli()
                .try_get_matches_from(["ting", "config", "set", "api-url", "https://ting.example"])
                .is_err()
        );
    }
}
