#![recursion_limit = "512"]
mod activity;
mod analyzer;
mod artifacts;
mod browser;
mod capabilities;
mod channels;
mod computer;
mod config;
mod connectors;
mod context_fit;
mod conversations;
mod coordinator;
mod dashboard;
mod discord;
mod documents;
mod exact;
mod google;
mod images;
mod integrations;
mod kitten;
mod management;
mod markup;
mod mcp_servers;
mod meetings;
mod model_catalog;
mod model_defaults;
mod notes;
mod ocr;
mod oracle;
mod panel;
mod ratelimit;
mod realtime;
mod runs;
mod scheduler;
mod seed;
mod server;
mod slack;
mod speech;
mod stuck;
mod telegram;
mod turn_context;
mod video;
mod whatsapp;
mod whatsapp_qr;
mod work;

use std::{path::PathBuf, sync::Arc};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("Hive gateway Rust: {error}");
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--prepare-test-home") {
        let neutral = args.last().map(String::as_str) == Some("--neutral");
        if args.len() != 3 + usize::from(neutral) {
            return Err(
                "Uso: --prepare-test-home ORIGEN DESTINO [--neutral] (Hive anterior detenido)"
                    .into(),
            );
        }
        config::copy_home(&PathBuf::from(&args[1]), &PathBuf::from(&args[2]))?;
        if neutral {
            for line in config::neutralize_home(&PathBuf::from(&args[2]))? {
                println!("{line}");
            }
        }
        return Ok(());
    }
    if args.iter().any(|a| a == "--help") {
        println!(
            "hive-gateway-rust [start [--skip-check]]\nHIVE_HOME: perfil HiveDB; HIVE_PORT: puerto local (18790)\n--check-config: valida HiveDB y credenciales del proveedor sin llamar al modelo\n--prepare-test-home ORIGEN DESTINO [--neutral]: copia aislada con Hive detenido (--neutral apaga MCP y pausa el cron en la copia)"
        );
        return Ok(());
    }
    if !args.is_empty()
        && args != ["start"]
        && args != ["start", "--skip-check"]
        && args != ["--check-config"]
    {
        return Err("Argumentos desconocidos; usa --help".into());
    }
    let home = config::home()?;
    // Why a provider refuses a request (its own text) stays on this machine, never in a reply.
    hive_agent_core::provider::log_refusals_to(home.join("logs").join("provider-refusals.log"));
    let state = Arc::new(config::App::open(home)?);
    // The rows this gateway needs when it runs alone, and Piper's move to Kitten (only what is absent).
    seed::ensure(&state)?;
    if let Ok(owner) = state.owner_id() {
        google::sync_capabilities(&state, &owner, google::SyncReason::Boot);
    }
    // The local voice comes up by itself only when it is already installed (a download is the person's call).
    kitten::autostart(&state);
    if args == ["--check-config"] {
        state.selection()?;
        println!("HiveDB y configuración de chat Rust válidas (sin llamadas al modelo)");
        return Ok(());
    }
    let port: u16 = std::env::var("HIVE_PORT")
        .unwrap_or_else(|_| "18790".into())
        .parse()?;
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await?;
    println!("hive-gateway-rust listo en {}", listener.local_addr()?);
    tokio::spawn(scheduler::run(state.clone()));
    tokio::spawn(telegram::run(state.clone()));
    tokio::spawn(discord::run(state.clone()));
    tokio::spawn(slack::run(state.clone()));
    tokio::spawn(whatsapp_qr::run(state.clone()));
    tokio::spawn(mcp_servers::run(state.clone()));
    let shutdown = async {
        #[cfg(unix)]
        {
            let mut term =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                    .expect("SIGTERM");
            tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = term.recv() => {} }
        }
        #[cfg(not(unix))]
        let _ = tokio::signal::ctrl_c().await;
    };
    let app = state.clone();
    accept_loop(
        || async { listener.accept().await.map(|(stream, _)| stream) },
        shutdown,
        move |stream| {
            // Replies are written whole: without this, Nagle holds the tail of a large reply until the
            // client's delayed ACK arrives (tens of milliseconds per request).
            let _ = stream.set_nodelay(true);
            let app = app.clone();
            async move {
                let _ = server::connection(app, stream).await;
            }
        },
    )
    .await;
    state.shutdown.cancel();
    Ok(())
}

/// Connections served at once; the rest wait in the system's queue until one ends.
const MAX_CONNECTIONS: usize = 512;

/// Serve connections until `shutdown`. Failing to accept one (no file descriptors left, a client that
/// hung up first) is about that moment, not about the gateway: say so, wait a little and go on.
async fn accept_loop<S, A, H>(
    accept: impl Fn() -> A,
    shutdown: impl Future<Output = ()>,
    handle: impl Fn(S) -> H,
) where
    A: Future<Output = std::io::Result<S>>,
    H: Future<Output = ()> + Send + 'static,
{
    let slots = Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS));
    let mut failing = false;
    let serve = async {
        // The semaphore is never closed.
        while let Ok(slot) = slots.clone().acquire_owned().await {
            match accept().await {
                Ok(stream) => {
                    failing = false;
                    let work = handle(stream);
                    tokio::spawn(async move {
                        work.await;
                        drop(slot);
                    });
                }
                Err(error) => {
                    // Once per streak: it can fail many times a second for as long as it lasts.
                    if !std::mem::replace(&mut failing, true) {
                        eprintln!("Hive gateway Rust: no se pudo aceptar una conexión: {error}");
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
            }
        }
    };
    tokio::select! { _ = shutdown => {}, _ = serve => {} }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn a_failed_accept_does_not_stop_the_gateway_and_connections_are_bounded() {
        let (tries, served) = (AtomicUsize::new(0), Arc::new(AtomicUsize::new(0)));
        let count = served.clone();
        accept_loop(
            || async {
                match tries.fetch_add(1, Ordering::SeqCst) {
                    0 | 1 => Err(std::io::Error::other("too many open files")),
                    _ => Ok(()),
                }
            },
            tokio::time::sleep(std::time::Duration::from_millis(1500)),
            move |()| {
                count.fetch_add(1, Ordering::SeqCst);
                std::future::pending()
            },
        )
        .await;
        assert_eq!(served.load(Ordering::SeqCst), MAX_CONNECTIONS);
    }
}
