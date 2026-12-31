mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::{Gate, plugin, probe, state};
use mh_core::{Error, Manifest, Plugin, PluginState, Runtime, ServiceKey};

struct Value(u32);

fn provider(value: u32) -> Arc<dyn Plugin> {
    plugin(
        Manifest::new("source").provides::<Value>(),
        move |ctx| async move {
            ctx.provide::<Value>(Arc::new(Value(value)))?;
            Ok(())
        },
    )
}

fn counter(name: &'static str) -> (Arc<dyn Plugin>, Arc<AtomicUsize>) {
    let count = Arc::new(AtomicUsize::new(0));
    let calls = count.clone();
    let p = plugin(Manifest::new(name), move |_| {
        calls.fetch_add(1, Ordering::SeqCst);
        async { Ok(()) }
    });
    (p, count)
}

#[tokio::test]
async fn replace_provider_and_reorder_retained_services() {
    let rt = Runtime::new();
    let (client, ctx) = probe(Manifest::new("client").requires::<Value>());
    let (other, count) = counter("other");
    let source = provider(1);
    rt.add(source.clone()).unwrap();
    rt.add(client.clone()).unwrap();
    rt.add(other.clone()).unwrap();
    rt.start().await.unwrap();
    let value = || ctx.get().require::<Value>().unwrap().0;
    assert_eq!(value(), 1);

    let extra = probe(Manifest::new("extra")).0;
    rt.reconfigure(vec![other.clone(), source, client.clone(), extra])
        .await
        .unwrap();
    assert_eq!(rt.status()[0].name, "other");
    assert_eq!(state(&rt, "extra"), PluginState::Active);
    rt.reconfigure(vec![client, other, provider(2)])
        .await
        .unwrap();
    assert_eq!(value(), 2);
    assert_eq!(count.load(Ordering::SeqCst), 1);
    assert_eq!(rt.status().len(), 3);
    rt.shutdown().await;
}

#[tokio::test]
async fn validation_and_apply_failure_restore_previous_graph() {
    let rt = Runtime::new();
    let (client, ctx) = probe(Manifest::new("client").requires::<Value>());
    let source = provider(7);
    rt.add(client.clone()).unwrap();
    rt.add(source).unwrap();
    rt.start().await.unwrap();
    let error = rt.reconfigure(vec![client.clone()]).await.unwrap_err();
    assert_eq!(error, Error::ServiceUnavailable(ServiceKey::of::<Value>()));
    assert_eq!(ctx.get().require::<Value>().unwrap().0, 7);
    let broken = plugin(Manifest::new("broken").requires::<Value>(), |_| async {
        anyhow::bail!("broken settings")
    });
    let error = rt
        .reconfigure(vec![client, provider(9), broken])
        .await
        .unwrap_err();
    assert!(error.to_string().contains("broken settings"));
    assert_eq!(ctx.get().require::<Value>().unwrap().0, 7);
    assert_eq!(rt.status().len(), 2);
    rt.shutdown().await;
}

#[tokio::test]
async fn disabled_names_stay_disabled_and_commands_wait_for_reload() {
    let rt = Runtime::new();
    rt.add(provider(1)).unwrap();
    rt.start().await.unwrap();
    rt.disable("source").await.unwrap();
    let (client, ctx) = probe(Manifest::new("client").requires::<Value>());
    let gate = Gate::new();
    let wait = gate.clone();
    let slow = plugin(Manifest::new("slow"), move |_| {
        let wait = wait.clone();
        async move {
            wait.wait().await;
            Ok(())
        }
    });
    let host = rt.clone();
    let task = tokio::spawn(async move { host.reconfigure(vec![provider(2), client, slow]).await });
    common::until("candidate applies", || {
        rt.status().iter().any(|p| p.name == "slow")
    })
    .await;
    assert_eq!(state(&rt, "source"), PluginState::Disabled);
    assert_eq!(state(&rt, "client"), PluginState::Pending);
    let host = rt.clone();
    let enable = tokio::spawn(async move { host.enable("source").await });
    tokio::task::yield_now().await;
    assert_eq!(state(&rt, "source"), PluginState::Disabled);
    gate.open();
    task.await.unwrap().unwrap();
    enable.await.unwrap().unwrap();
    assert_eq!(ctx.get().require::<Value>().unwrap().0, 2);
    rt.shutdown().await;
}
