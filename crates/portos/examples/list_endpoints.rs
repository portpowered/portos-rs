//! Lists every endpoint the token can see, following all pages.
//!
//! `PORTOS_ACCESS_TOKEN=... cargo run -p portos --example list_endpoints`
#![allow(clippy::print_stdout, clippy::print_stderr)]

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), portos::Error> {
    let Ok(token) = std::env::var("PORTOS_ACCESS_TOKEN") else {
        eprintln!("set PORTOS_ACCESS_TOKEN");
        return Ok(());
    };
    let client = portos::Client::with_token(token)?;
    for endpoint in client.list_endpoints().await? {
        println!("{}  {}  {}", endpoint.id, endpoint.r#type, endpoint.name.value);
    }
    Ok(())
}
