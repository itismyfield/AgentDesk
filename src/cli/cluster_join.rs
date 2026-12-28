use clap::Subcommand;

#[derive(Subcommand)]
pub(crate) enum ClusterAction {
    #[command(about = "Prepare a new runner and start its registry heartbeat")]
    Join {
        #[arg(long, help = "Registered hub instance ID")]
        hub_id: String,
        #[arg(long, help = "Approved Tailnet origin of the hub")]
        hub_origin: String,
        #[arg(long, help = "Unused instance ID for the new runner")]
        runner_id: String,
        #[arg(long, help = "The runner's own Tailnet HTTPS origin")]
        runner_origin: String,
        #[arg(long, help = "Shared PostgreSQL host")]
        pg_host: String,
        #[arg(long, help = "Shared PostgreSQL port")]
        pg_port: u16,
        #[arg(long, help = "Shared PostgreSQL database name")]
        pg_database: String,
        #[arg(
            long,
            help = "Reach the shared PostgreSQL through an already open loopback SSH tunnel"
        )]
        pg_tunnel: bool,
    },
}
