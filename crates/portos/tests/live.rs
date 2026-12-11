//! Live checks against Port OS. They skip unless `PORTOS_ACCESS_TOKEN` is set, never print the
//! token, and write only to a simulator they create (`sdk-test-rust-<random>`), deleted at the end.
#![allow(clippy::print_stdout, clippy::unwrap_used, clippy::expect_used)]

use portos::{Client, Target, capabilities::power, models as m, params as p};

fn client() -> Option<Client> {
    let token = std::env::var("PORTOS_ACCESS_TOKEN")
        .ok()
        .filter(|token| !token.is_empty())?;
    let mut builder = Client::builder().bearer_token(token);
    if let Ok(base_url) = std::env::var("PORTOS_BASE_URL") {
        builder = builder.base_url(base_url);
    }
    Some(builder.build().unwrap())
}

#[tokio::test]
async fn sign_in_list_and_query() {
    let Some(client) = client() else {
        println!("skipped: PORTOS_ACCESS_TOKEN is not set");
        return;
    };
    // Sign-in check: one authenticated page.
    let first = client
        .endpoints()
        .list_endpoints(&p::ListEndpointsParams {
            max_results: Some(1),
            ..Default::default()
        })
        .await
        .expect("signed in");
    println!("signed in; first page has {} endpoint(s)", first.results.len());

    // Paginated list: small pages, at most three of them.
    let mut pages = client.endpoints().list_endpoints_pages(p::ListEndpointsParams {
        max_results: Some(2),
        ..Default::default()
    });
    let (mut count, mut seen) = (0, 0);
    while let Some(page) = pages.next_page().await {
        seen += page.unwrap().results.len();
        count += 1;
        if count == 3 {
            break;
        }
    }
    println!("paginated list: {count} page(s), {seen} endpoint(s)");

    // Query: an exact name nothing should have.
    let found = client
        .find_endpoints_by_name("sdk-test-rust-no-such-endpoint")
        .await
        .unwrap();
    println!("query matched {} endpoint(s)", found.len());
    assert_eq!(found.len(), 0);
}

#[tokio::test]
async fn simulator_create_control_delete() {
    let Some(client) = client() else {
        println!("skipped: PORTOS_ACCESS_TOKEN is not set");
        return;
    };
    let name = format!("sdk-test-rust-{}", &portos::new_idempotency_key().unwrap()[..8]);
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
        .await
        .unwrap();
    println!("created simulator {name}");
    let outcome = control(&client, &simulator).await;
    let deleted = delete(&client, &simulator.id).await;
    println!("deleted simulator {name}: {}", deleted.is_ok());
    outcome.unwrap();
    deleted.unwrap();
}

async fn control(client: &Client, simulator: &m::Simulator) -> Result<(), portos::Error> {
    let endpoint_id = match simulator.associated_endpoint_id.clone() {
        Some(id) => id,
        None => client
            .endpoint_simulators()
            .get_simulator(&p::GetSimulatorParams {
                id: simulator.id.clone(),
            })
            .await?
            .associated_endpoint_id
            .ok_or_else(|| portos::Error::Config("the simulator has no endpoint".to_owned()))?,
    };
    for (label, request) in [
        (
            "turn-on",
            client
                .control(Target::endpoint(&endpoint_id), &power::turn_on())
                .await?,
        ),
        (
            "turn-off",
            client
                .control(Target::endpoint(&endpoint_id), &power::turn_off())
                .await?,
        ),
    ] {
        let done = client.wait_for_result(&request).await?;
        println!(
            "{label}: {} (results {}, errors {})",
            done.status,
            done.results.len(),
            done.errors.len()
        );
        assert!(portos::is_final(&done), "{label} did not finish");
    }
    let power = client.read_attribute(&endpoint_id, power::attributes::POWER).await?;
    println!("power attribute: {:?}", power.map(|attribute| attribute.value));
    Ok(())
}

async fn delete(client: &Client, id: &str) -> Result<(), portos::Error> {
    let simulators = client.endpoint_simulators();
    let current = simulators
        .get_simulator(&p::GetSimulatorParams { id: id.to_owned() })
        .await?;
    simulators
        .delete_simulator(&p::DeleteSimulatorParams {
            id: id.to_owned(),
            if_match: portos::quoted(&current.etag),
            ..Default::default()
        })
        .await
}
