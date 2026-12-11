//! Creates a simulated light, turns it on and off, reads its power state, and deletes it.
//! It touches nothing else in the account.
//!
//! `PORTOS_ACCESS_TOKEN=... cargo run -p portos --example control_simulator`
#![allow(clippy::print_stdout, clippy::print_stderr)]

use portos::{Client, Target, capabilities::power, models as m, params as p};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), portos::Error> {
    let Ok(token) = std::env::var("PORTOS_ACCESS_TOKEN") else {
        eprintln!("set PORTOS_ACCESS_TOKEN");
        return Ok(());
    };
    let client = Client::with_token(token)?;
    let name = format!("sdk-example-rust-{}", &portos::new_idempotency_key()?[..8]);
    let simulator = client
        .endpoint_simulators()
        .upsert_simulator(
            &p::UpsertSimulatorParams::default(),
            &m::UpsertSimulatorRequest {
                name: m::TypeValue {
                    r#type: "PLAIN".to_owned(),
                    value: name.clone(),
                },
                device_type: m::UpsertSimulatorRequestDeviceType::Light,
                ..Default::default()
            },
        )
        .await?;
    println!("created {name} ({})", simulator.id);
    let outcome = drive(&client, &simulator).await;
    // Always delete what we created, with the current etag for If-Match.
    let current = client
        .endpoint_simulators()
        .get_simulator(&p::GetSimulatorParams {
            id: simulator.id.clone(),
        })
        .await?;
    client
        .endpoint_simulators()
        .delete_simulator(&p::DeleteSimulatorParams {
            id: simulator.id.clone(),
            if_match: portos::quoted(&current.etag),
            ..Default::default()
        })
        .await?;
    println!("deleted {}", simulator.id);
    outcome
}

async fn drive(client: &Client, simulator: &m::Simulator) -> Result<(), portos::Error> {
    let Some(endpoint_id) = simulator.associated_endpoint_id.as_deref() else {
        println!("the simulator has no endpoint yet");
        return Ok(());
    };
    let on = client.control(Target::endpoint(endpoint_id), &power::turn_on()).await?;
    println!("turn-on -> {}", client.wait_for_result(&on).await?.status);
    let off = client
        .control(Target::endpoint(endpoint_id), &power::turn_off())
        .await?;
    println!("turn-off -> {}", client.wait_for_result(&off).await?.status);
    let state = client.read_attribute(endpoint_id, power::attributes::POWER).await?;
    println!("power: {:?}", state.map(|attribute| attribute.value));
    Ok(())
}
