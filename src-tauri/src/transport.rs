use std::{fs::File, io, net::IpAddr, sync::Arc};

use rustls::{
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{verify_tls12_signature, verify_tls13_signature, WebPkiSupportedAlgorithms},
    pki_types::{CertificateDer, ServerName, UnixTime},
    ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
};

pub(crate) struct Endpoint {
    pub hostname: String,
    pub port: u16,
    pub dial_address: Option<IpAddr>,
}

pub(crate) fn ensure_crypto_provider() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        // Some drivers use Rustls's process default. Explicitly select ring
        // because the SQL Server driver also enables AWS-LC for its own TLS.
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

pub(crate) fn tls_client(verify: bool, ca_path: Option<&str>) -> io::Result<ClientConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?;
    if !verify {
        return Ok(builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(EncryptionOnly(
                provider.signature_verification_algorithms,
            )))
            .with_no_client_auth());
    }

    let mut roots = RootCertStore::empty();
    if let Some(path) = ca_path {
        let mut pem = io::BufReader::new(File::open(path)?);
        for cert in rustls_pemfile::certs(&mut pem) {
            roots.add(cert?).map_err(io::Error::other)?;
        }
    } else {
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    }
    if roots.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "No trusted CA certificates were found.",
        ));
    }
    Ok(builder.with_root_certificates(roots).with_no_client_auth())
}

// Legacy prefer/require profiles negotiate encryption without an identity check.
// The TLS handshake still checks possession of the certificate's private key.
#[derive(Debug)]
struct EncryptionOnly(WebPkiSupportedAlgorithms);

impl ServerCertVerifier for EncryptionOnly {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, signature, &self.0)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, signature, &self.0)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_schemes()
    }
}

use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::{TcpListener, TcpStream},
    task::{JoinHandle, JoinSet},
};
use uuid::Uuid;

use crate::domain::{ConnectionProfile, SshConfig};

pub(crate) trait ConnectionStream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> ConnectionStream for T {}
pub(crate) type BoxedStream = Box<dyn ConnectionStream>;

fn ssh_secrets() -> &'static Mutex<HashMap<Uuid, String>> {
    static SECRETS: OnceLock<Mutex<HashMap<Uuid, String>>> = OnceLock::new();
    SECRETS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn update_ssh_secret(id: Uuid, password: Option<String>) {
    let mut secrets = ssh_secrets().lock().expect("SSH credentials lock");
    if let Some(password) = password {
        secrets.insert(id, password);
    } else {
        secrets.remove(&id);
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum RouteError {
    #[error("Enter the SSH password for this connection.")]
    MissingPassword,
    #[error("The SSH host key did not match the configured fingerprint.")]
    UntrustedHost,
    #[error("The SSH server rejected the credentials.")]
    Authentication,
    #[error("Connection transport timed out.")]
    Timeout,
    #[error("SSH transport failed: {0}")]
    Ssh(#[from] russh::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

struct PinnedHost {
    fingerprint: String,
    rejected: Arc<std::sync::atomic::AtomicBool>,
}

impl russh::client::Handler for PinnedHost {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        key: &russh::keys::PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        use std::sync::atomic::Ordering;
        let matches = key.public_key().fingerprint(russh::keys::HashAlg::Sha256).to_string()
            == self.fingerprint;
        self.rejected.store(!matches, Ordering::Relaxed);
        Ok(matches)
    }
}

pub(crate) struct SshRoute(russh::client::Handle<PinnedHost>);

impl SshRoute {
    async fn connect(config: &SshConfig, password: String) -> Result<Self, RouteError> {
        use std::sync::atomic::{AtomicBool, Ordering};

        let rejected = Arc::new(AtomicBool::new(false));
        let handler = PinnedHost {
            fingerprint: config.fingerprint.clone(),
            rejected: rejected.clone(),
        };
        let ssh_config = Arc::new(russh::client::Config {
            inactivity_timeout: Some(Duration::from_secs(60)),
            keepalive_interval: Some(Duration::from_secs(15)),
            ..Default::default()
        });
        let connect =
            russh::client::connect(ssh_config, (config.host.as_str(), config.port), handler);
        let mut session = match tokio::time::timeout(Duration::from_secs(15), connect).await {
            Ok(Ok(session)) => session,
            Ok(Err(_)) if rejected.load(Ordering::Relaxed) => {
                return Err(RouteError::UntrustedHost)
            }
            Ok(Err(error)) => return Err(error.into()),
            Err(_) => return Err(RouteError::Timeout),
        };
        let auth = tokio::time::timeout(
            Duration::from_secs(15),
            session.authenticate_password(&config.username, password),
        )
        .await
        .map_err(|_| RouteError::Timeout)??;
        if !auth.success() {
            return Err(RouteError::Authentication);
        }
        Ok(Self(session))
    }

    async fn stream(&self, host: &str, port: u16) -> Result<BoxedStream, RouteError> {
        let channel = self
            .0
            .channel_open_direct_tcpip(host, port.into(), "127.0.0.1", 0);
        let channel = tokio::time::timeout(Duration::from_secs(15), channel)
            .await
            .map_err(|_| RouteError::Timeout)??;
        Ok(Box::new(channel.into_stream()))
    }
}

pub(crate) async fn ssh_route(profile: &ConnectionProfile) -> Result<Option<SshRoute>, RouteError> {
    let Some(config) = &profile.ssh else {
        return Ok(None);
    };
    let password = ssh_secrets()
        .lock()
        .expect("SSH credentials lock")
        .get(&profile.id)
        .cloned()
        .ok_or(RouteError::MissingPassword)?;
    Ok(Some(SshRoute::connect(config, password).await?))
}

pub(crate) async fn connect_stream(
    route: Option<&SshRoute>,
    host: &str,
    port: u16,
    tls: Option<ClientConfig>,
) -> Result<BoxedStream, RouteError> {
    let stream: BoxedStream = if let Some(route) = route {
        route.stream(host, port).await?
    } else {
        Box::new(
            tokio::time::timeout(Duration::from_secs(15), TcpStream::connect((host, port)))
                .await
                .map_err(|_| RouteError::Timeout)??,
        )
    };
    let Some(tls) = tls else {
        return Ok(stream);
    };
    let host = ServerName::try_from(host.to_owned()).map_err(io::Error::other)?;
    let handshake = tokio_rustls::TlsConnector::from(Arc::new(tls)).connect(host, stream);
    Ok(Box::new(
        tokio::time::timeout(Duration::from_secs(15), handshake)
            .await
            .map_err(|_| RouteError::Timeout)??,
    ))
}

pub(crate) struct RouteLease {
    pub endpoint: Endpoint,
    listener: JoinHandle<()>,
}

impl Drop for RouteLease {
    fn drop(&mut self) {
        self.listener.abort();
    }
}

// Drivers that open their own TCP connections use a loopback listener. Only
// this lease owns the listener and all its forwarding tasks.
pub(crate) async fn forward_route(
    route: SshRoute,
    hostname: &str,
    port: u16,
    tls: Option<ClientConfig>,
) -> Result<RouteLease, RouteError> {
    let initial = connect_stream(Some(&route), hostname, port, tls.clone()).await?;
    let loopback = std::net::Ipv4Addr::LOCALHOST;
    let listener = TcpListener::bind((loopback, 0)).await?;
    let local_port = listener.local_addr()?.port();
    let hostname = hostname.to_owned();
    let target = hostname.clone();
    let listener = tokio::spawn(async move {
        let route = Arc::new(route);
        let mut initial = Some(initial);
        let mut forwards = JoinSet::new();
        loop {
            tokio::select! {
                result = listener.accept() => {
                    let Ok((mut local, _)) = result else { break; };
                    let route = route.clone();
                    let target = target.clone();
                    let tls = tls.clone();
                    let initial = initial.take();
                    forwards.spawn(async move {
                        let remote = match initial {
                            Some(stream) => Ok(stream),
                            None => connect_stream(Some(&route), &target, port, tls).await,
                        };
                        if let Ok(mut remote) = remote {
                            let _ = tokio::io::copy_bidirectional(&mut local, &mut remote).await;
                        }
                    });
                }
                _ = forwards.join_next(), if !forwards.is_empty() => {}
            }
        }
    });
    Ok(RouteLease {
        endpoint: Endpoint {
            hostname,
            port: local_port,
            dial_address: Some(loopback.into()),
        },
        listener,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        connectors::{neo4j_connector, postgres, redis_connector},
        domain::{ConnectionConfig, DatabaseKind, Neo4jScheme, PostgresSslMode, TlsConfig},
        redis_model::RedisResponse,
        result_model::Value,
        test_support::{required_env, test_bastion, TEST_SSH_PASSWORD},
    };

    fn profile(kind: DatabaseKind, config: ConnectionConfig) -> ConnectionProfile {
        ConnectionProfile {
            id: Uuid::new_v4(),
            display_name: "Disposable transport fixture".into(),
            kind,
            config,
            secret_refs: Vec::new(),
            last_used_at: None,
            ssh: None,
        }
    }

    #[tokio::test]
    #[ignore = "requires disposable TLS Redis, PostgreSQL, Neo4j and SSH key fixtures"]
    async fn remote_transport() {
        let pg = required_env("DBVERSE_TEST_PG_URL")
            .parse::<tokio_postgres::Config>()
            .unwrap();
        let pg_port = pg.get_ports()[0];
        let pg_password = pg
            .get_password()
            .map(|password| std::str::from_utf8(password).unwrap());
        let redis_port = required_env("DBVERSE_TEST_REDIS_PORT").parse().unwrap();
        let neo4j_port = required_env("DBVERSE_TEST_NEO4J_PORT").parse().unwrap();
        let neo4j_password = required_env("DBVERSE_TEST_NEO4J_PASSWORD");
        let ca = required_env("DBVERSE_TEST_PG_CA");
        let bastion = test_bastion(vec![pg_port, redis_port, neo4j_port]).await;

        let mut redis = profile(
            DatabaseKind::Redis,
            ConnectionConfig::Redis {
                host: "localhost".into(),
                port: redis_port,
                username: None,
                db: 0,
                key_separator: ":".into(),
                tls: Some(TlsConfig {
                    root_certificate: Some(ca.clone()),
                }),
            },
        );
        assert!(
            matches!(redis_connector::execute_redis_command(&redis, None, "PING").await.unwrap(), RedisResponse::Status { value } if value == "PONG")
        );
        let mut wrong = redis.clone();
        if let ConnectionConfig::Redis { host, .. } = &mut wrong.config {
            *host = "127.0.0.1".into();
        }
        assert!(redis_connector::execute_redis_command(&wrong, None, "PING")
            .await
            .is_err());
        if let ConnectionConfig::Redis { tls, .. } = &mut wrong.config {
            *tls = Some(TlsConfig {
                root_certificate: None,
            });
        }
        if let ConnectionConfig::Redis { host, .. } = &mut wrong.config {
            *host = "localhost".into();
        }
        assert!(redis_connector::execute_redis_command(&wrong, None, "PING")
            .await
            .is_err());

        let mut postgres_profile = profile(
            DatabaseKind::Postgresql,
            ConnectionConfig::Postgresql {
                host: "localhost".into(),
                port: pg_port,
                database: pg.get_dbname().unwrap().into(),
                username: pg.get_user().unwrap().into(),
                ssl_mode: PostgresSslMode::VerifyFull,
                tls_root_certificate: Some(ca),
            },
        );
        let mut neo4j = profile(
            DatabaseKind::Neo4j,
            ConnectionConfig::Neo4j {
                host: "localhost".into(),
                port: neo4j_port,
                scheme: Neo4jScheme::Bolt,
                username: "neo4j".into(),
                database: "neo4j".into(),
            },
        );

        for profile in [&mut redis, &mut postgres_profile, &mut neo4j] {
            profile.ssh = Some(bastion.config.clone());
            update_ssh_secret(profile.id, Some(TEST_SSH_PASSWORD.into()));
            assert!(!serde_json::to_string(profile)
                .unwrap()
                .contains(TEST_SSH_PASSWORD));
        }
        assert!(
            matches!(redis_connector::execute_redis_command(&redis, None, "PING").await.unwrap(), RedisResponse::Status { value } if value == "PONG")
        );
        let (client, driver) = postgres::open_postgres(&postgres_profile, pg_password, None)
            .await
            .unwrap();
        assert_eq!(
            postgres::execute_postgres_query(&client, "SELECT 1")
                .await
                .unwrap()
                .rows,
            vec![vec![Value::Integer(1)]]
        );
        drop(client);
        drop(driver);
        let graph = neo4j_connector::execute_neo4j_query(
            &neo4j,
            Some(&neo4j_password),
            "RETURN 1 AS value",
        )
        .await
        .unwrap();
        assert_eq!(graph.table.rows, vec![vec![Value::Integer(1)]]);

        let route = ssh_route(&redis).await.unwrap().unwrap();
        let lease = forward_route(route, "localhost", redis_port, None)
            .await
            .unwrap();
        let listener = lease.endpoint.port;
        drop(lease);
        tokio::time::timeout(Duration::from_secs(2), async {
            while TcpStream::connect(("127.0.0.1", listener)).await.is_ok() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("listener should close when the lease is dropped");

        let mut bad_key = redis.clone();
        bad_key.ssh.as_mut().unwrap().fingerprint = "SHA256:incorrect".into();
        assert!(matches!(
            ssh_route(&bad_key).await,
            Err(RouteError::UntrustedHost)
        ));
        update_ssh_secret(redis.id, Some("wrong password".into()));
        assert!(matches!(
            ssh_route(&redis).await,
            Err(RouteError::Authentication)
        ));
        for profile in [redis, postgres_profile, neo4j] {
            update_ssh_secret(profile.id, None);
            assert!(matches!(
                ssh_route(&profile).await,
                Err(RouteError::MissingPassword)
            ));
        }
    }
}
