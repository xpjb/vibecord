use std::{env, net::SocketAddr, path::PathBuf};
use vibecord_proto::IceServer;
use vibecord_server::{ServerConfig, default_ice_servers};

#[tokio::main]
async fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let mut server_name =
        env::var("VIBENET_SERVER_NAME").unwrap_or_else(|_| "Vibecord".into());
    let mut public_listen: SocketAddr = env::var("VIBENET_PUBLIC_LISTEN")
        .unwrap_or_else(|_| "127.0.0.1:8080".into())
        .parse()
        .expect("valid VIBENET_PUBLIC_LISTEN");
    let mut admin_listen: SocketAddr = env::var("VIBENET_ADMIN_LISTEN")
        .unwrap_or_else(|_| "127.0.0.1:8081".into())
        .parse()
        .expect("valid VIBENET_ADMIN_LISTEN");
    let mut public_url =
        env::var("VIBENET_PUBLIC_URL").unwrap_or_else(|_| "http://127.0.0.1:8080".into());
    let mut data_dir = PathBuf::from(env::var("VIBENET_DATA_DIR").unwrap_or_else(|_| "data".into()));
    let mut web_dir =
        PathBuf::from(env::var("VIBENET_WEB_DIR").unwrap_or_else(|_| "web-dist".into()));
    let mut fonts_dir =
        PathBuf::from(env::var("VIBENET_FONTS_DIR").unwrap_or_else(|_| "assets/fonts".into()));
    let mut releases_dir =
        PathBuf::from(env::var("VIBENET_RELEASES_DIR").unwrap_or_else(|_| "releases".into()));
    let mut turn_url = env::var("VIBENET_TURN_URL").ok();
    let mut turn_user = env::var("VIBENET_TURN_USER").ok();
    let mut turn_pass = env::var("VIBENET_TURN_PASS").ok();

    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--server-name" => server_name = args.next().expect("value for --server-name"),
            "--public-listen" => {
                public_listen = args
                    .next()
                    .expect("value for --public-listen")
                    .parse()
                    .expect("valid socket addr");
            }
            "--admin-listen" => {
                admin_listen = args
                    .next()
                    .expect("value for --admin-listen")
                    .parse()
                    .expect("valid socket addr");
            }
            "--public-url" => public_url = args.next().expect("value for --public-url"),
            "--data-dir" => data_dir = PathBuf::from(args.next().expect("value for --data-dir")),
            "--web-dir" => web_dir = PathBuf::from(args.next().expect("value for --web-dir")),
            "--fonts-dir" => {
                fonts_dir = PathBuf::from(args.next().expect("value for --fonts-dir"));
            }
            "--releases-dir" => {
                releases_dir = PathBuf::from(args.next().expect("value for --releases-dir"));
            }
            "--turn-url" => turn_url = Some(args.next().expect("value for --turn-url")),
            "--turn-user" => turn_user = Some(args.next().expect("value for --turn-user")),
            "--turn-pass" => turn_pass = Some(args.next().expect("value for --turn-pass")),
            "--help" | "-h" => {
                eprintln!(
                    "vibecordd [--server-name NAME] [--public-listen ADDR] [--admin-listen ADDR] [--public-url URL] [--data-dir DIR] [--web-dir DIR] [--fonts-dir DIR] [--releases-dir DIR] [--turn-url URL --turn-user USER --turn-pass PASS]"
                );
                return;
            }
            other => {
                eprintln!("unknown argument: {other}");
                std::process::exit(2);
            }
        }
    }

    let mut ice_servers = default_ice_servers();
    if let Some(url) = turn_url.filter(|u| !u.trim().is_empty()) {
        ice_servers.push(IceServer {
            urls: vec![url],
            username: turn_user,
            credential: turn_pass,
        });
    }

    let config = ServerConfig {
        server_name,
        public_listen,
        admin_listen,
        public_url,
        data_dir,
        web_dir,
        fonts_dir,
        releases_dir,
        ice_servers,
    };

    if let Err(err) = vibecord_server::serve(config).await {
        log::error!("{err}");
        std::process::exit(1);
    }
}
