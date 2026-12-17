use std::sync::Arc;

use serde_json::json;

use super::*;
use crate::testing::{FakeSystem, TestAgent, eventually, within};

const PAGE: &str = "https://shop.example";

fn origin() -> Source {
    Source::Origin {
        origin: PAGE.to_owned(),
    }
}

fn template(width_mm: f64) -> PrintTemplate {
    serde_json::from_value(json!({
        "version": 1,
        "name": "Label",
        "page": {"widthMm": width_mm, "heightMm": 40},
        "elements": [{
            "type": "text", "id": "name", "xMm": 2, "yMm": 2,
            "widthMm": 30, "heightMm": 8, "text": "{{name}}"
        }]
    }))
    .unwrap()
}

fn input() -> DesignInput {
    DesignInput {
        template: Some(template(60.0)),
        data: Some(json!({"name": "Alice"})),
        title: Some("  Shipping label ".to_owned()),
    }
}

fn drain(events: &mut tokio::sync::broadcast::Receiver<Event>) -> Vec<Event> {
    std::iter::from_fn(|| events.try_recv().ok())
        .filter(|event| {
            matches!(
                event,
                Event::DesignRequested { .. } | Event::DesignEnded { .. }
            )
        })
        .collect()
}

/// Starts a design request in the background and returns its id once open.
async fn open(
    t: &TestAgent,
    input: DesignInput,
    timeout: Duration,
) -> (
    String,
    tokio::task::JoinHandle<Result<PrintTemplate, AgentError>>,
) {
    let inner = Arc::clone(t.agent.inner());
    let task = tokio::spawn(async move { inner.design(origin(), input, timeout).await });
    eventually("the design request", || t.agent.design_request().is_some()).await;
    (t.agent.design_request().unwrap().id, task)
}

#[tokio::test]
async fn saving_delivers_the_template_and_ends_the_session() {
    let t = TestAgent::start(FakeSystem::new(&[])).await;
    let mut events = t.agent.subscribe();
    let (id, task) = open(&t, input(), DESIGN_TIMEOUT).await;

    let request = t.agent.design_request().unwrap();
    assert!(request.id.starts_with("dsg_"), "{}", request.id);
    assert_eq!(request.origin, PAGE);
    assert_eq!(request.title.as_deref(), Some("Shipping label"));
    assert_eq!(request.data, Some(json!({"name": "Alice"})));
    let shown = serde_json::to_value(Event::DesignRequested {
        request: request.clone(),
    })
    .unwrap();
    assert_eq!(shown["type"], "designRequested");
    assert_eq!(shown["request"]["title"], "Shipping label");
    assert_eq!(shown["request"]["template"]["page"]["widthMm"], 60.0);
    assert!(shown["request"]["requestedAt"].is_string());

    let saved = template(80.0);
    t.agent.finish_design(&id, Some(saved.clone())).unwrap();
    assert_eq!(within(task).await.unwrap().unwrap(), saved);
    assert_eq!(t.agent.design_request(), None);
    assert_eq!(
        drain(&mut events),
        [
            Event::DesignRequested { request },
            Event::DesignEnded { id: id.clone() }
        ]
    );
    // Answered once only.
    assert_eq!(
        t.agent.finish_design(&id, None).unwrap_err().code,
        ErrorCode::DesignCanceled
    );
}

#[tokio::test]
async fn one_session_at_a_time() {
    let t = TestAgent::start(FakeSystem::new(&[])).await;
    let (id, task) = open(&t, DesignInput::default(), DESIGN_TIMEOUT).await;
    let busy = t
        .agent
        .inner()
        .design(origin(), DesignInput::default(), DESIGN_TIMEOUT)
        .await
        .unwrap_err();
    assert_eq!(busy.code, ErrorCode::DesignBusy);
    assert_eq!(t.agent.design_request().unwrap().id, id, "kept the first");

    t.agent.finish_design(&id, None).unwrap();
    let canceled = within(task).await.unwrap().unwrap_err();
    assert_eq!(canceled.code, ErrorCode::DesignCanceled);
    // Free again.
    let (next, task) = open(&t, DesignInput::default(), DESIGN_TIMEOUT).await;
    assert_ne!(next, id);
    task.abort();
}

#[tokio::test]
async fn an_invalid_template_on_finish_keeps_the_session_open() {
    let t = TestAgent::start(FakeSystem::new(&[])).await;
    let (id, task) = open(&t, input(), DESIGN_TIMEOUT).await;
    let mut events = t.agent.subscribe();

    let err = t.agent.finish_design(&id, Some(template(5.0))).unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidTemplate);
    assert_eq!(t.agent.design_request().unwrap().id, id);
    assert!(!task.is_finished());
    assert_eq!(drain(&mut events), []);
    // A wrong id is not this session.
    assert_eq!(
        t.agent
            .finish_design("dsg_0000000000000000", Some(template(60.0)))
            .unwrap_err()
            .code,
        ErrorCode::DesignCanceled
    );

    t.agent.finish_design(&id, Some(template(60.0))).unwrap();
    assert_eq!(within(task).await.unwrap().unwrap(), template(60.0));
}

#[tokio::test]
async fn timeout_ends_the_session() {
    let t = TestAgent::start(FakeSystem::new(&[])).await;
    let mut events = t.agent.subscribe();
    let err = within(t.agent.inner().design(
        origin(),
        DesignInput::default(),
        Duration::from_millis(50),
    ))
    .await
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::WaitTimeout);
    assert_eq!(t.agent.design_request(), None);
    let seen = drain(&mut events);
    let [
        Event::DesignRequested { request },
        Event::DesignEnded { id },
    ] = &seen[..]
    else {
        panic!("unexpected events {seen:?}");
    };
    assert_eq!(&request.id, id);
    assert_eq!(
        t.agent
            .finish_design(id, Some(template(60.0)))
            .unwrap_err()
            .code,
        ErrorCode::DesignCanceled
    );
}

#[tokio::test]
async fn a_dropped_waiter_ends_the_session() {
    let t = TestAgent::start(FakeSystem::new(&[])).await;
    let mut events = t.agent.subscribe();
    let (id, task) = open(&t, DesignInput::default(), DESIGN_TIMEOUT).await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(t.agent.design_request(), None);
    assert!(matches!(
        &drain(&mut events)[..],
        [Event::DesignRequested { .. }, Event::DesignEnded { id: ended }] if *ended == id
    ));
    assert_eq!(
        t.agent.finish_design(&id, None).unwrap_err().code,
        ErrorCode::DesignCanceled
    );
}

#[tokio::test]
async fn input_is_validated_before_opening() {
    let t = TestAgent::start(FakeSystem::new(&[])).await;
    let mut events = t.agent.subscribe();
    let design = |source: Source, input: DesignInput| {
        let inner = Arc::clone(t.agent.inner());
        async move {
            inner
                .design(source, input, DESIGN_TIMEOUT)
                .await
                .unwrap_err()
                .code
        }
    };
    let device = Source::Device {
        device_id: "dev_1".to_owned(),
        device_name: "Phone".to_owned(),
    };
    assert_eq!(
        design(device, DesignInput::default()).await,
        ErrorCode::OriginNotAuthorized
    );
    assert_eq!(
        design(Source::Local, DesignInput::default()).await,
        ErrorCode::OriginNotAuthorized
    );
    let bad = DesignInput {
        template: Some(template(5.0)),
        ..DesignInput::default()
    };
    assert_eq!(design(origin(), bad).await, ErrorCode::InvalidTemplate);
    for data in [json!("x"), json!(3), json!([{"a": 1}, 2])] {
        let bad = DesignInput {
            data: Some(data),
            ..DesignInput::default()
        };
        assert_eq!(design(origin(), bad).await, ErrorCode::BadRequest);
    }
    let long = DesignInput {
        title: Some("x".repeat(MAX_TITLE_CHARS + 1)),
        ..DesignInput::default()
    };
    assert_eq!(design(origin(), long).await, ErrorCode::BadRequest);
    assert_eq!(drain(&mut events), []);
    assert_eq!(t.agent.design_request(), None);

    // Blank titles and an array of records are fine.
    let ok = DesignInput {
        title: Some("  ".to_owned()),
        data: Some(json!([{"name": "A"}, {"name": "B"}])),
        template: None,
    };
    let (_, task) = open(&t, ok, DESIGN_TIMEOUT).await;
    assert_eq!(t.agent.design_request().unwrap().title, None);
    task.abort();
}

#[test]
fn input_json_rejects_unknown_fields() {
    let parsed: DesignInput = serde_json::from_value(json!({"title": "A", "data": null})).unwrap();
    assert_eq!(parsed.title.as_deref(), Some("A"));
    assert_eq!(parsed.data, None);
    assert!(serde_json::from_value::<DesignInput>(json!({"templates": []})).is_err());
}

#[tokio::test]
async fn hosts_without_a_designer_refuse() {
    use crate::AgentOptions;
    use crate::agent::{Agent, Backends};
    use crate::bluetooth::BluetoothPairing;

    let dir = tempfile::tempdir().unwrap();
    let agent = Agent::start_with(
        AgentOptions {
            data_dir: dir.path().to_path_buf(),
            system: Box::new(FakeSystem::new(&[])),
            assets: None,
            html: None,
            server: None,
            design: false,
        },
        vec![0],
        Backends::new(BluetoothPairing::JustWorks),
    )
    .await
    .unwrap();
    let err = agent
        .design(origin(), DesignInput::default())
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::DesignUnavailable);
    assert_eq!(agent.design_request(), None);
    assert_eq!(
        agent.finish_design("dsg_1", None).unwrap_err().code,
        ErrorCode::DesignUnavailable
    );
}
