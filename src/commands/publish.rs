use crate::config::RootConfig;
use crate::config::convention::DEFAULT_REGISTRY_URL;
use crate::interfaces::oci::{
    self, ImageMetadata, LOGO_MAX_BYTES, LOGO_PNG_MEDIA_TYPE, MARKDOWN_MEDIA_TYPE, PNG_MAGIC,
    PROTOCOL_MEDIA_TYPE, SKILL_MEDIA_TYPE, TII_MEDIA_TYPE,
};
use crate::interfaces::repository::RepositoryUrl;
use crate::refs::ProtocolRef;
use clap::Args as ClapArgs;
use miette::IntoDiagnostic as _;
use oci_client::errors::{OciDistributionError, OciErrorCode};
use oci_client::secrets::RegistryAuth;

/// Environment variable holding the registry username for `trix publish`.
pub const REGISTRY_USERNAME_VAR: &str = "TX3_REGISTRY_USERNAME";
/// Environment variable holding the registry password or token for `trix publish`.
pub const REGISTRY_PASSWORD_VAR: &str = "TX3_REGISTRY_PASSWORD";
/// Environment variable naming the registry host the credential is for.
pub const REGISTRY_HOST_VAR: &str = "TX3_REGISTRY_HOST";

#[derive(ClapArgs)]
#[command(after_help = "\
Registry credentials:
  TX3_REGISTRY_USERNAME  Username to authenticate the push with.
  TX3_REGISTRY_PASSWORD  Password or token for that username.
  TX3_REGISTRY_HOST      Registry host (host[:port]) the credential is for;
                         defaults to the host of https://oci.tx3.land.
                         Write it as http://host[:port] to allow sending
                         the credential to that host over plain http.

Set both TX3_REGISTRY_USERNAME and TX3_REGISTRY_PASSWORD to push with
HTTP basic auth, or neither to push anonymously (local and test
registries). Setting only one is an error. The credential is sent only
to TX3_REGISTRY_HOST, and only over https unless TX3_REGISTRY_HOST
names that host with an http:// scheme: any other push fails before
anything is built. The credential is read from the environment only and
is never printed.")]
pub struct Args {}

/// Chooses the push auth from the two credential values: both set → basic
/// auth, neither → anonymous, exactly one → an error naming both variables.
/// An empty value counts as unset.
fn select_push_auth(
    username: Option<String>,
    password: Option<String>,
) -> miette::Result<RegistryAuth> {
    let username = username.filter(|v| !v.is_empty());
    let password = password.filter(|v| !v.is_empty());
    match (username, password) {
        (Some(username), Some(password)) => Ok(RegistryAuth::Basic(username, password)),
        (None, None) => Ok(RegistryAuth::Anonymous),
        (Some(_), None) | (None, Some(_)) => Err(miette::miette!(
            "registry credential is incomplete: set both {REGISTRY_USERNAME_VAR} and {REGISTRY_PASSWORD_VAR}, or neither to push anonymously"
        )),
    }
}

/// The auth a push is made with, and whether it carries a credential.
#[derive(Debug, PartialEq)]
struct PushAuth {
    auth: RegistryAuth,
    presented: bool,
}

/// Binds a selected credential to the one registry it is for:
/// `credential_host`, or the default registry's host when unset. A
/// credential is never sent to another host, nor over plain http unless
/// `credential_host` opts in with an `http://` scheme; an anonymous push
/// goes anywhere.
fn bind_push_auth(
    auth: RegistryAuth,
    credential_host: Option<String>,
    registry_url: &str,
    push_host: &str,
) -> miette::Result<PushAuth> {
    if matches!(auth, RegistryAuth::Anonymous) {
        return Ok(PushAuth {
            auth,
            presented: false,
        });
    }
    let credential_host = credential_host.filter(|h| !h.is_empty());
    let http_allowed = credential_host.as_deref().is_some_and(oci::uses_plain_http);
    let credential_host = credential_host
        .map(|h| oci::registry_host(&h).trim_end_matches('/').to_string())
        .unwrap_or_else(|| oci::registry_host(DEFAULT_REGISTRY_URL).to_string());
    if !credential_host.eq_ignore_ascii_case(push_host) {
        return Err(miette::miette!(
            "refusing to send the registry credential to {push_host}: {REGISTRY_USERNAME_VAR} and {REGISTRY_PASSWORD_VAR} are for {credential_host}; set {REGISTRY_HOST_VAR}={push_host} if the credential belongs to that registry"
        ));
    }
    if oci::uses_plain_http(registry_url) && !http_allowed {
        return Err(miette::miette!(
            "refusing to send the registry credential over plain http to {registry_url}: use an https:// registry url, or set {REGISTRY_HOST_VAR}=http://{push_host} to allow plain http for that registry"
        ));
    }
    Ok(PushAuth {
        auth,
        presented: true,
    })
}

fn push_auth_from_env(registry_url: &str, push_host: &str) -> miette::Result<PushAuth> {
    let auth = select_push_auth(
        std::env::var(REGISTRY_USERNAME_VAR).ok(),
        std::env::var(REGISTRY_PASSWORD_VAR).ok(),
    )?;
    bind_push_auth(
        auth,
        std::env::var(REGISTRY_HOST_VAR).ok(),
        registry_url,
        push_host,
    )
}

/// Whether the registry refused the push for lack of (valid) credentials.
fn is_auth_rejection(err: &OciDistributionError) -> bool {
    match err {
        OciDistributionError::UnauthorizedError { .. }
        | OciDistributionError::AuthenticationFailure(_) => true,
        OciDistributionError::ServerError { code, .. } => matches!(code, 401 | 403),
        OciDistributionError::RegistryError { envelope, .. } => envelope
            .errors
            .iter()
            .any(|e| matches!(e.code, OciErrorCode::Unauthorized | OciErrorCode::Denied)),
        _ => false,
    }
}

/// Turns a push failure into a diagnostic; an auth rejection names the
/// registry host, the credential variables and whether one was presented.
fn push_error(err: OciDistributionError, host: &str, presented: bool) -> miette::Report {
    if !is_auth_rejection(&err) {
        return miette::miette!("{err}");
    }
    let presented = if presented {
        "a credential was presented but the registry rejected it"
    } else {
        "no credential was presented"
    };
    miette::miette!(
        "registry {host} requires a credential to publish and {presented}; set {REGISTRY_USERNAME_VAR} and {REGISTRY_PASSWORD_VAR} to a credential with push access ({err})"
    )
}

/// Pushes the image with `push`'s auth; an auth rejection becomes the
/// diagnostic from [`push_error`], naming the host the push went to.
async fn push_image(
    registry_url: &str,
    reference: &oci_client::Reference,
    layers: &[oci_client::client::ImageLayer],
    config: oci_client::client::Config,
    manifest: oci_client::manifest::OciImageManifest,
    push: &PushAuth,
) -> miette::Result<oci_client::client::PushResponse> {
    oci::client_for(registry_url)
        .push(reference, layers, config, &push.auth, Some(manifest))
        .await
        .map_err(|err| push_error(err, reference.resolve_registry(), push.presented))
}

fn get_image_url(config: &RootConfig) -> String {
    let registry_url = config.registry_url();
    format!(
        "{}/image/{}%2F{}/tag/{}",
        registry_url,
        config.protocol.scope.clone().unwrap(),
        config.protocol.name.clone(),
        config.protocol.version.clone()
    )
}

/// Best-effort capture of the publishing working tree's HEAD commit. Used
/// for the `org.opencontainers.image.revision` annotation and the
/// `ImageMetadata.commit_sha` field. Returns `None` if the directory isn't
/// a git repo or `git` isn't on PATH — the publish still succeeds.
fn capture_commit_sha() -> Option<String> {
    let out = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?.trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

pub async fn run(_args: Args, config: &RootConfig) -> miette::Result<()> {
    let Some(scope) = config.protocol.scope.clone() else {
        return Err(miette::miette!("No scope found in trix.toml"));
    };

    let name = config.protocol.name.clone();
    let version = config.protocol.version.clone();
    let registry_url = config.registry_url();
    let protocol_ref = ProtocolRef::Registry {
        scope: scope.clone(),
        name: name.clone(),
        version: Some(version.clone()),
    };
    let image_reference = oci::reference_for(&registry_url, &protocol_ref)?;

    // Checked before building, so a half-set or misdirected credential fails fast.
    let push_auth = push_auth_from_env(&registry_url, image_reference.resolve_registry())?;

    // GitHub-anchored identity: a published protocol MUST declare the repo
    // that owns it as a URL, and that repo's owner segment MUST match
    // `scope`. The registry will independently verify the caller has push
    // to the repo; this preflight just catches typos before we push.
    let Some(repository) = config.protocol.repository.clone() else {
        return Err(miette::miette!(
            "`[protocol].repository` is required to publish — set it to a repository URL (e.g. 'https://github.com/{scope}/{}')",
            config.protocol.name
        ));
    };
    let parsed = RepositoryUrl::parse(&repository)?;
    if parsed.owner != scope {
        return Err(miette::miette!(
            "`[protocol].repository` owner '{}' does not match `[protocol].scope` '{scope}'",
            parsed.owner
        ));
    }
    let repository_short = parsed.short();
    let repository_url = parsed.url();

    let published_date = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let commit_sha = capture_commit_sha();

    let protocol = std::fs::read_to_string(config.protocol.main.clone()).into_diagnostic()?;

    let tii_path = crate::builder::build_tii(config)?;
    let tii_content = std::fs::read_to_string(&tii_path).into_diagnostic()?;

    // Validated up front, like the logo, so a bad skill fails before any push.
    let skill = match config.protocol.skill.as_deref() {
        Some(path) => {
            let transactions = crate::interfaces::discover_transactions(tii_content.as_bytes())
                .into_iter()
                .collect();
            Some(crate::interfaces::skill::load(path, &transactions)?)
        }
        None => None,
    };

    let mut image_layers = vec![oci_client::client::ImageLayer::new(
        protocol.as_bytes().to_vec(),
        PROTOCOL_MEDIA_TYPE.to_string(),
        None,
    )];

    image_layers.push(oci_client::client::ImageLayer::new(
        tii_content.as_bytes().to_vec(),
        TII_MEDIA_TYPE.to_string(),
        None,
    ));

    if config.protocol.readme.is_some() {
        let readme =
            std::fs::read_to_string(config.protocol.readme.clone().unwrap()).into_diagnostic()?;
        image_layers.push(oci_client::client::ImageLayer::new(
            readme.as_bytes().to_vec(),
            MARKDOWN_MEDIA_TYPE.to_string(),
            None,
        ));
    }

    if let Some(logo_path) = config.protocol.logo.clone() {
        let bytes = std::fs::read(&logo_path).map_err(|e| {
            miette::miette!(
                "failed to read `[protocol].logo` at '{}': {e}",
                logo_path.display()
            )
        })?;
        if bytes.len() > LOGO_MAX_BYTES {
            return Err(miette::miette!(
                "`[protocol].logo` at '{}' is {} bytes; limit is {} bytes",
                logo_path.display(),
                bytes.len(),
                LOGO_MAX_BYTES
            ));
        }
        if !bytes.starts_with(&PNG_MAGIC) {
            return Err(miette::miette!(
                "`[protocol].logo` at '{}' is not a PNG (missing magic bytes)",
                logo_path.display()
            ));
        }
        image_layers.push(oci_client::client::ImageLayer::new(
            bytes,
            LOGO_PNG_MEDIA_TYPE.to_string(),
            None,
        ));
    }

    if let Some(bytes) = skill {
        image_layers.push(oci_client::client::ImageLayer::new(
            bytes,
            SKILL_MEDIA_TYPE.to_string(),
            None,
        ));
    }

    let image_config = oci_client::client::Config {
        data: serde_json::to_vec(&ImageMetadata {
            name: name.clone(),
            scope: scope.clone(),
            published_date,
            // OCI-standard creation time so registries (zot) can order tags and
            // resolve the newest version; mirrors the image.created annotation.
            created: oci::created_timestamp(published_date),
            repository_url: Some(repository_url.clone()),
            description: config.protocol.description.clone(),
            version: Some(version.clone()),
            repository: Some(repository_short.clone()),
            commit_sha: commit_sha.clone(),
        })
        .into_diagnostic()?,
        media_type: oci_client::manifest::IMAGE_CONFIG_MEDIA_TYPE.to_string(),
        annotations: None,
    };

    let mut annotations = std::collections::BTreeMap::from([
        (
            "org.opencontainers.image.created".to_string(),
            chrono::DateTime::from_timestamp(published_date, 0)
                .unwrap()
                .to_rfc3339(),
        ),
        ("org.opencontainers.image.vendor".to_string(), scope.clone()),
        ("org.opencontainers.image.title".to_string(), name.clone()),
        (
            "org.opencontainers.image.version".to_string(),
            version.clone(),
        ),
        (
            "org.opencontainers.image.description".to_string(),
            config.protocol.description.clone().unwrap_or_default(),
        ),
        (
            "org.opencontainers.image.source".to_string(),
            repository_url.clone(),
        ),
        (
            "land.tx3.protocol.repository".to_string(),
            repository_short.clone(),
        ),
    ]);
    if let Some(sha) = &commit_sha {
        annotations.insert("org.opencontainers.image.revision".to_string(), sha.clone());
    }

    let image_manifest = oci_client::manifest::OciImageManifest::build(
        &image_layers,
        &image_config,
        Some(annotations),
    );

    let digest = push_image(
        &registry_url,
        &image_reference,
        &image_layers,
        image_config,
        image_manifest,
        &push_auth,
    )
    .await?;

    println!("Image pushed successfully!");
    println!("Image URL: {}", get_image_url(config));
    println!("Manifest URL: {}", digest.manifest_url);

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn some(v: &str) -> Option<String> {
        Some(v.to_string())
    }

    #[test]
    fn both_values_select_basic_auth() {
        let auth = select_push_auth(some("alice"), some("s3cret")).unwrap();
        assert_eq!(auth, RegistryAuth::Basic("alice".into(), "s3cret".into()));
    }

    #[test]
    fn neither_value_selects_anonymous() {
        assert_eq!(
            select_push_auth(None, None).unwrap(),
            RegistryAuth::Anonymous
        );
        assert_eq!(
            select_push_auth(some(""), some("")).unwrap(),
            RegistryAuth::Anonymous
        );
    }

    #[test]
    fn one_value_is_an_error_naming_both_variables() {
        for (user, pass) in [(some("alice"), None), (None, some("s3cret"))] {
            let msg = select_push_auth(user, pass).unwrap_err().to_string();
            assert!(msg.contains(REGISTRY_USERNAME_VAR), "{msg}");
            assert!(msg.contains(REGISTRY_PASSWORD_VAR), "{msg}");
            assert!(!msg.contains("s3cret"), "{msg}");
        }
    }

    #[test]
    fn unauthorized_push_names_host_variables_and_presence() {
        let err = || OciDistributionError::UnauthorizedError {
            url: "https://registry.example/v2/scope/name/blobs/uploads/".into(),
        };
        let anonymous = push_error(err(), "registry.example", false).to_string();
        assert!(anonymous.contains("requires a credential"), "{anonymous}");
        assert!(anonymous.contains("registry.example"), "{anonymous}");
        assert!(anonymous.contains(REGISTRY_USERNAME_VAR), "{anonymous}");
        assert!(anonymous.contains(REGISTRY_PASSWORD_VAR), "{anonymous}");
        assert!(
            anonymous.contains("no credential was presented"),
            "{anonymous}"
        );

        let rejected = push_error(err(), "registry.example", true).to_string();
        assert!(
            rejected.contains("a credential was presented"),
            "{rejected}"
        );
    }

    #[test]
    fn server_401_and_403_are_auth_rejections() {
        for code in [401, 403] {
            let err = OciDistributionError::ServerError {
                code,
                url: "https://registry.example/v2/".into(),
                message: String::new(),
            };
            assert!(is_auth_rejection(&err), "{code}");
        }
        let err = OciDistributionError::ServerError {
            code: 500,
            url: "https://registry.example/v2/".into(),
            message: String::new(),
        };
        assert!(!is_auth_rejection(&err));
        let msg = push_error(err, "registry.example", false).to_string();
        assert!(!msg.contains("requires a credential"), "{msg}");
    }
    #[test]
    fn anonymous_push_goes_to_any_host() {
        let push = bind_push_auth(
            RegistryAuth::Anonymous,
            None,
            "http://evil.example",
            "evil.example",
        )
        .unwrap();
        assert_eq!(
            push,
            PushAuth {
                auth: RegistryAuth::Anonymous,
                presented: false
            }
        );
    }

    #[test]
    fn credential_defaults_to_the_default_registry_host() {
        let basic = || RegistryAuth::Basic("alice".into(), "s3cret".into());
        let push = bind_push_auth(basic(), None, "https://oci.tx3.land", "oci.tx3.land").unwrap();
        assert_eq!(
            push,
            PushAuth {
                auth: basic(),
                presented: true
            }
        );
        // An empty host variable counts as unset.
        assert!(bind_push_auth(basic(), some(""), "oci.tx3.land", "OCI.tx3.land").is_ok());
    }

    #[test]
    fn credential_is_refused_for_another_host() {
        let basic = RegistryAuth::Basic("alice".into(), "s3cret".into());
        let msg = bind_push_auth(basic, None, "https://evil.example", "evil.example")
            .unwrap_err()
            .to_string();
        assert!(msg.contains("evil.example"), "{msg}");
        assert!(msg.contains("oci.tx3.land"), "{msg}");
        assert!(msg.contains(REGISTRY_USERNAME_VAR), "{msg}");
        assert!(msg.contains(REGISTRY_PASSWORD_VAR), "{msg}");
        assert!(msg.contains(REGISTRY_HOST_VAR), "{msg}");
        assert!(!msg.contains("s3cret"), "{msg}");
    }

    #[test]
    fn host_variable_names_the_credential_host() {
        let basic = || RegistryAuth::Basic("alice".into(), "s3cret".into());
        for host in ["localhost:5000", "https://localhost:5000/"] {
            assert!(
                bind_push_auth(
                    basic(),
                    some(host),
                    "https://localhost:5000",
                    "localhost:5000"
                )
                .is_ok(),
                "{host}"
            );
        }
        let to = |url: &str| bind_push_auth(basic(), some("localhost:5000"), url, url);
        assert!(to("oci.tx3.land").is_err());
        assert!(to("localhost:5001").is_err());
    }

    #[test]
    fn credential_is_refused_over_plain_http_by_default() {
        let basic = || RegistryAuth::Basic("alice".into(), "s3cret".into());
        let url = "http://oci.tx3.land";
        for host in [None, some("oci.tx3.land"), some("https://oci.tx3.land")] {
            let msg = bind_push_auth(basic(), host.clone(), url, "oci.tx3.land")
                .unwrap_err()
                .to_string();
            assert!(msg.contains("plain http"), "{host:?}: {msg}");
            assert!(msg.contains(url), "{msg}");
            assert!(
                msg.contains(&format!("{REGISTRY_HOST_VAR}=http://oci.tx3.land")),
                "{msg}"
            );
            assert!(!msg.contains("s3cret"), "{msg}");
        }
    }

    #[test]
    fn http_host_variable_allows_plain_http_to_that_host_only() {
        let basic = || RegistryAuth::Basic("alice".into(), "s3cret".into());
        let host = || some("http://localhost:5000");
        let push = bind_push_auth(basic(), host(), "http://localhost:5000", "localhost:5000");
        assert!(push.unwrap().presented);
        // The opt-in also covers https to that host, and never another host.
        assert!(bind_push_auth(basic(), host(), "localhost:5000", "localhost:5000").is_ok());
        let other = bind_push_auth(basic(), host(), "http://evil.example", "evil.example");
        assert!(other.unwrap_err().to_string().contains("evil.example"));
    }

    /// A registry stand-in that answers every request 401 with a basic-auth
    /// challenge and records each request's `Authorization` header.
    fn refusing_registry() -> (
        String,
        std::sync::Arc<std::sync::Mutex<Vec<Option<String>>>>,
    ) {
        use std::io::{BufRead as _, BufReader, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let host = listener.local_addr().unwrap().to_string();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut authorization = None;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':')
                        && k.eq_ignore_ascii_case("authorization")
                    {
                        authorization = Some(v.trim().to_string());
                    }
                }
                log.lock().unwrap().push(authorization);
                let _ = stream.write_all(
                    b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"test\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        });
        (host, seen)
    }

    /// Pushes a one-layer image to [`refusing_registry`] with `auth` bound to
    /// its host; returns the error text and the recorded headers.
    fn push_to_refusing_registry(auth: RegistryAuth) -> (String, Vec<Option<String>>) {
        let (host, seen) = refusing_registry();
        let registry_url = format!("http://{host}");
        let err = push_with(&registry_url, auth);
        assert!(err.contains("requires a credential"), "{err}");
        assert!(err.contains(&host), "{err}");
        let seen = seen.lock().unwrap().clone();
        (err, seen)
    }

    /// Pushes a one-layer image to `registry_url` with `auth` bound to that
    /// registry; returns the error text.
    fn push_with(registry_url: &str, auth: RegistryAuth) -> String {
        let registry_url = registry_url.to_string();
        let reference = oci::reference_for(
            &registry_url,
            &ProtocolRef::Registry {
                scope: "acme".into(),
                name: "widget".into(),
                version: Some("0.1.0".into()),
            },
        )
        .unwrap();
        let push = bind_push_auth(
            auth,
            Some(registry_url.clone()),
            &registry_url,
            reference.resolve_registry(),
        )
        .unwrap();
        let layers = vec![oci_client::client::ImageLayer::new(
            b"protocol".to_vec(),
            PROTOCOL_MEDIA_TYPE.to_string(),
            None,
        )];
        let config = oci_client::client::Config {
            data: b"{}".to_vec(),
            media_type: oci_client::manifest::IMAGE_CONFIG_MEDIA_TYPE.to_string(),
            annotations: None,
        };
        let manifest = oci_client::manifest::OciImageManifest::build(&layers, &config, None);
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime
            .block_on(push_image(
                &registry_url,
                &reference,
                &layers,
                config,
                manifest,
                &push,
            ))
            .err()
            .expect("the registry refuses every push")
            .to_string()
    }

    /// A listener that records the first bytes of each connection and
    /// answers plain-http requests 401 with a basic-auth challenge, so a
    /// client that talks http to it would send the credential next.
    fn first_bytes_registry() -> (String, std::sync::Arc<std::sync::Mutex<Vec<Vec<u8>>>>) {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let host = listener.local_addr().unwrap().to_string();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                log.lock().unwrap().push(buf[..n].to_vec());
                if buf[..n].is_ascii() {
                    let _ = stream.write_all(
                        b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"test\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                }
            }
        });
        (host, seen)
    }

    #[test]
    fn credentialed_push_to_an_https_url_speaks_tls() {
        // An https:// url and a url with no scheme both go over https.
        for scheme in ["https://", ""] {
            let (host, seen) = first_bytes_registry();
            push_with(
                &format!("{scheme}{host}"),
                RegistryAuth::Basic("alice".into(), "s3cret".into()),
            );
            let seen = seen.lock().unwrap().clone();
            assert!(!seen.is_empty(), "{scheme}");
            // 0x16 opens a TLS handshake record; plain http would start "GET".
            assert!(
                seen.iter().all(|b| b.first() == Some(&0x16)),
                "{scheme}: {seen:?}"
            );
            let cleartext = String::from_utf8_lossy(&seen.concat()).to_ascii_lowercase();
            assert!(!cleartext.contains("authorization"), "{scheme}: {seen:?}");
        }
    }

    #[test]
    fn push_sends_the_bound_credential() {
        let (err, seen) =
            push_to_refusing_registry(RegistryAuth::Basic("alice".into(), "s3cret".into()));
        assert!(err.contains("a credential was presented"), "{err}");
        assert!(!err.contains("s3cret"), "{err}");
        // base64("alice:s3cret"), sent on the requests after the challenge.
        assert!(
            seen.iter()
                .any(|h| h.as_deref() == Some("Basic YWxpY2U6czNjcmV0")),
            "{seen:?}"
        );
    }

    #[test]
    fn anonymous_push_sends_no_credential() {
        let (err, seen) = push_to_refusing_registry(RegistryAuth::Anonymous);
        assert!(err.contains("no credential was presented"), "{err}");
        assert!(seen.iter().all(Option::is_none), "{seen:?}");
        assert!(!seen.is_empty());
    }
}
