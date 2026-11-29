pub(crate) fn required_env(name: &str) -> String {
    std::env::var(name)
        .unwrap_or_else(|_| panic!("Set {name} for the disposable database fixture."))
}

pub(crate) struct TestBastion {
    pub config: crate::domain::SshConfig,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for TestBastion {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(crate) const TEST_SSH_PASSWORD: &str = "disposable SSH password";

pub(crate) async fn test_bastion(ports: Vec<u16>) -> TestBastion {
    use russh::{keys::HashAlg, server::Server};
    use std::{sync::Arc, time::Duration};
    use tokio::net::TcpListener;

    let key = russh::keys::load_secret_key(required_env("DBVERSE_TEST_SSH_HOST_KEY"), None)
        .expect("invalid disposable SSH host key");
    let fingerprint = key.public_key().fingerprint(HashAlg::Sha256).to_string();
    let config = Arc::new(russh::server::Config {
        keys: vec![key],
        auth_rejection_time: Duration::ZERO,
        ..Default::default()
    });
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        let mut fixture = Bastion(Arc::new(ports));
        fixture.run_on_socket(config, &listener).await.unwrap();
    });
    TestBastion {
        config: crate::domain::SshConfig {
            host: "127.0.0.1".into(),
            port,
            username: "dbverse".into(),
            fingerprint,
        },
        task,
    }
}

#[derive(Clone)]
struct Bastion(std::sync::Arc<Vec<u16>>);

impl russh::server::Server for Bastion {
    type Handler = Self;

    fn new_client(&mut self, _: Option<std::net::SocketAddr>) -> Self::Handler {
        self.clone()
    }
}

impl russh::server::Handler for Bastion {
    type Error = russh::Error;

    async fn auth_password(
        &mut self,
        username: &str,
        password: &str,
    ) -> Result<russh::server::Auth, Self::Error> {
        Ok(if username == "dbverse" && password == TEST_SSH_PASSWORD {
            russh::server::Auth::Accept
        } else {
            russh::server::Auth::reject()
        })
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: russh::Channel<russh::server::Msg>,
        host: &str,
        port: u32,
        _: &str,
        _: u32,
        reply: russh::server::ChannelOpenHandle,
        _: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        let Ok(port) = u16::try_from(port) else {
            return Ok(());
        };
        if !matches!(host, "localhost" | "127.0.0.1") || !self.0.contains(&port) {
            return Ok(());
        }
        let Ok(mut target) = tokio::net::TcpStream::connect(("127.0.0.1", port)).await else {
            return Ok(());
        };
        reply.accept().await;
        tokio::spawn(async move {
            let mut forward = channel.into_stream();
            let _ = tokio::io::copy_bidirectional(&mut target, &mut forward).await;
        });
        Ok(())
    }
}
