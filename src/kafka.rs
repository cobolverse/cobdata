//! Kafka topics: one Avro message per record, in the Confluent wire format
//! when there is a schema registry (a zero byte, the schema's id, the data).
//!
//! Reading takes a snapshot: everything in the topic when it starts, then
//! it stops, so a topic reads like a file. No consumer group is involved.

use crate::avro;
use crate::value::{Rec, Value};
use crate::{err, Error, Result};
use rdkafka::admin::{AdminClient, AdminOptions, NewTopic, TopicReplication};
use rdkafka::client::DefaultClientContext;
use rdkafka::config::ClientConfig;
use rdkafka::consumer::{BaseConsumer, Consumer};
use rdkafka::error::{KafkaError, RDKafkaErrorCode};
use rdkafka::message::Message;
use rdkafka::producer::{BaseRecord, DeliveryResult, Producer, ProducerContext, ThreadedProducer};
use rdkafka::{ClientContext, Offset, TopicPartitionList};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Debug, Clone, Default)]
pub struct Options {
    pub topic: String,
    /// librdkafka properties, `bootstrap.servers` among them.
    pub properties: Vec<(String, String)>,
    /// URL of a Confluent-compatible schema registry. Without one, messages are bare Avro.
    pub registry: Option<String>,
    /// `user:password` for the registry.
    pub registry_auth: Option<String>,
    /// Field whose value becomes the message key (`cust_id`, `header.branch`).
    pub key: Option<String>,
}

const WAIT: Duration = Duration::from_secs(30);

impl From<KafkaError> for Error {
    fn from(e: KafkaError) -> Self {
        Error(format!("Kafka: {e}"))
    }
}

fn config(o: &Options) -> ClientConfig {
    let mut c = ClientConfig::new();
    c.set("client.id", "cobdata");
    for (k, v) in &o.properties {
        c.set(k, v);
    }
    c
}

struct Registry {
    url: String,
    auth: Option<String>,
}

impl Registry {
    fn new(o: &Options) -> Option<Registry> {
        use base64::Engine;
        let auth = o.registry_auth.as_ref().map(|a| format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(a)));
        o.registry.as_ref().map(|u| Registry { url: u.trim_end_matches('/').to_string(), auth })
    }

    fn answer(url: &str, r: std::result::Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> Result<serde_json::Value> {
        let mut r = r.map_err(|e| Error(format!("schema registry {url}: {e}")))?;
        let ok = r.status().is_success();
        let status = r.status();
        let text = r.body_mut().read_to_string().map_err(|e| Error(format!("schema registry {url}: {e}")))?;
        if !ok {
            return err!("schema registry {url}: {status} {}", text.trim());
        }
        serde_json::from_str(&text).map_err(|e| Error(format!("schema registry {url}: {e}")))
    }

    fn agent() -> ureq::Agent {
        // an error status is an answer too: its body says what is wrong
        ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(WAIT)).build().into()
    }

    /// Register the schema (or find it, if it is there already) and return its id.
    fn register(&self, topic: &str, schema: &str) -> Result<u32> {
        let url = format!("{}/subjects/{topic}-value/versions", self.url);
        let mut req = Self::agent().post(&url).header("Content-Type", "application/vnd.schemaregistry.v1+json");
        if let Some(a) = &self.auth {
            req = req.header("Authorization", a);
        }
        let body = serde_json::json!({ "schema": schema }).to_string();
        let j = Self::answer(&url, req.send(body))?;
        j["id"].as_u64().map(|i| i as u32).ok_or_else(|| Error(format!("schema registry {url}: no id in the answer")))
    }

    fn fetch(&self, id: u32) -> Result<avro::Schema> {
        let url = format!("{}/schemas/ids/{id}", self.url);
        let mut req = Self::agent().get(&url);
        if let Some(a) = &self.auth {
            req = req.header("Authorization", a);
        }
        let j = Self::answer(&url, req.call())?;
        avro::Schema::parse(j["schema"].as_str().unwrap_or(""))
    }
}

/// Notes the first message the broker refused.
#[derive(Clone, Default)]
struct Failures(Arc<Mutex<Option<String>>>);

impl ClientContext for Failures {}

impl ProducerContext for Failures {
    type DeliveryOpaque = ();
    fn delivery(&self, r: &DeliveryResult<'_>, _: ()) {
        if let (Err((e, _)), Ok(mut slot)) = (r, self.0.lock()) {
            slot.get_or_insert_with(|| e.to_string());
        }
    }
}

pub struct Writer {
    producer: ThreadedProducer<Failures>,
    failures: Failures,
    topic: String,
    id: Option<u32>,
    /// Column positions leading to the key.
    key: Option<Vec<usize>>,
}

impl Writer {
    pub fn new(o: &Options, rec: &Rec) -> Result<Writer> {
        let key = o.key.as_ref().map(|k| key_path(rec, k)).transpose()?;
        create(o)?;
        let id = Registry::new(o).map(|r| r.register(&o.topic, &avro::schema(rec).to_string())).transpose()?;
        let failures = Failures::default();
        let mut c = config(o);
        // retries can't reorder or repeat records
        c.set("enable.idempotence", "true");
        if !o.properties.iter().any(|(k, _)| k == "compression.type") {
            c.set("compression.type", "gzip");
        }
        let producer = c.create_with_context(failures.clone())?;
        Ok(Writer { producer, failures, topic: o.topic.clone(), id, key })
    }

    pub fn write(&mut self, rec: &Rec, v: &Value) -> Result<()> {
        let mut body = vec![];
        if let Some(id) = self.id {
            body.push(0);
            body.extend(id.to_be_bytes());
        }
        avro::encode(rec, v, &mut body)?;
        let key = self.key.as_ref().map(|p| key_text(rec, v, p)).unwrap_or_default();
        loop {
            let mut m = BaseRecord::<str, [u8]>::to(&self.topic).payload(&body);
            if self.key.is_some() {
                m = m.key(&key);
            }
            match self.producer.send(m) {
                Ok(()) => return self.check(),
                // the queue is full: let the broker catch up
                Err((KafkaError::MessageProduction(RDKafkaErrorCode::QueueFull), _)) => {
                    self.check()?;
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err((e, _)) => return Err(e.into()),
            }
        }
    }

    fn check(&self) -> Result<()> {
        match self.failures.0.lock() {
            Ok(f) if f.is_some() => err!("Kafka: a message was not delivered: {}", f.as_deref().unwrap_or("")),
            _ => Ok(()),
        }
    }

    /// Wait until the broker has every message.
    pub fn finish(self) -> Result<()> {
        // as long as messages keep going out, keep waiting
        let mut left = self.producer.in_flight_count();
        while left > 0 {
            if let Err(e) = self.producer.flush(WAIT) {
                let now = self.producer.in_flight_count();
                if now >= left {
                    return err!("Kafka: {now} messages were not delivered: {e}");
                }
                left = now;
            } else {
                left = 0;
            }
        }
        self.check()
    }
}

/// Make the topic if it isn't there, with one partition: records stay in file order.
fn create(o: &Options) -> Result<()> {
    let admin: AdminClient<DefaultClientContext> = config(o).create()?;
    let meta = admin.inner().fetch_metadata(Some(&o.topic), WAIT)?;
    let found = meta.topics().iter().any(|t| t.name() == o.topic && t.error().is_none() && !t.partitions().is_empty());
    if found {
        return Ok(());
    }
    let topic = NewTopic::new(&o.topic, 1, TopicReplication::Fixed(-1));
    let done = futures_block(admin.create_topics([&topic], &AdminOptions::new().operation_timeout(Some(WAIT))))?;
    for r in done {
        match r {
            Ok(_) | Err((_, RDKafkaErrorCode::TopicAlreadyExists)) => {}
            Err((t, e)) => return err!("Kafka: can't create topic {t}: {e}"),
        }
    }
    Ok(())
}

/// Wait for one future; cobdata has no async runtime and needs only this.
fn futures_block<F: std::future::Future>(f: F) -> F::Output {
    struct Unpark(std::thread::Thread);
    impl std::task::Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Arc::new(Unpark(std::thread::current())).into();
    let mut cx = std::task::Context::from_waker(&waker);
    let mut f = std::pin::pin!(f);
    loop {
        match f.as_mut().poll(&mut cx) {
            std::task::Poll::Ready(v) => return v,
            std::task::Poll::Pending => std::thread::park(),
        }
    }
}

fn key_path(rec: &Rec, key: &str) -> Result<Vec<usize>> {
    let mut path = vec![];
    let mut at = rec;
    let parts: Vec<&str> = key.split('.').collect();
    for (i, part) in parts.iter().enumerate() {
        let Some(n) = at.cols.iter().position(|c| c.name == *part) else {
            return err!("--key {key}: no field called {part} in {}", at.name);
        };
        path.push(n);
        match (&at.cols[n].ty, i + 1 == parts.len()) {
            (crate::value::Ty::Rec(r), false) => at = r,
            (crate::value::Ty::Rec(_) | crate::value::Ty::List { .. }, true) | (_, false) => return err!("--key {key} is not an elementary field"),
            _ => {}
        }
    }
    Ok(path)
}

fn key_text(rec: &Rec, v: &Value, path: &[usize]) -> String {
    let mut rec = rec;
    let mut v = v;
    for i in path {
        let Value::Rec(vs) = v else { return String::new() };
        v = &vs[*i];
        match &rec.cols[*i].ty {
            crate::value::Ty::Rec(r) => rec = r,
            crate::value::Ty::Dec { scale, .. } => {
                if let Value::Dec(n) = v {
                    return crate::value::dec_to_string(*n, *scale);
                }
            }
            _ => {}
        }
    }
    match v {
        Value::Str(s) => s.clone(),
        Value::Int(n) => n.to_string(),
        Value::F32(n) => n.to_string(),
        Value::F64(n) => n.to_string(),
        Value::Bytes(b) => crate::value::to_hex(b),
        _ => String::new(),
    }
}

pub fn read(o: &Options, rec: &Rec, unknown: &mut Vec<String>, each: &mut dyn FnMut(Value) -> Result<()>) -> Result<()> {
    let mut c = config(o);
    // librdkafka wants a group id, but nothing is committed
    c.set("group.id", "cobdata").set("enable.auto.commit", "false").set("enable.partition.eof", "true");
    let consumer: BaseConsumer = c.create()?;
    let meta = consumer.fetch_metadata(Some(&o.topic), WAIT)?;
    let parts: Vec<i32> = match meta.topics().iter().find(|t| t.name() == o.topic) {
        Some(t) if t.error().is_none() => t.partitions().iter().map(|p| p.id()).collect(),
        _ => vec![],
    };
    if parts.is_empty() {
        return err!("Kafka: there is no topic {}", o.topic);
    }
    let registry = Registry::new(o);
    let own = avro::Schema::parse(&avro::schema(rec).to_string())?;
    let mut schemas: HashMap<u32, avro::Schema> = HashMap::new();
    // one partition after another, so the order is the same every time
    for p in parts {
        let (low, high) = consumer.fetch_watermarks(&o.topic, p, WAIT)?;
        if low >= high {
            continue;
        }
        let mut list = TopicPartitionList::new();
        list.add_partition_offset(&o.topic, p, Offset::Offset(low))?;
        consumer.assign(&list)?;
        loop {
            let m = match consumer.poll(WAIT) {
                None => return err!("Kafka: no message from {} partition {p} in {} seconds", o.topic, WAIT.as_secs()),
                // the last offsets can be transaction markers, which are never delivered
                Some(Err(KafkaError::PartitionEOF(_))) => break,
                Some(m) => m?,
            };
            if m.offset() >= high {
                break;
            }
            // a message with no value deletes a key; it holds no record
            if let Some(body) = m.payload() {
                let at = |e: Error| Error(format!("{} partition {p} offset {}: {e}", o.topic, m.offset()));
                let v = match &registry {
                    None => own.decode(&mut &*body, rec, unknown).map_err(at)?,
                    Some(r) => {
                        let (head, mut data) = match body.split_at_checked(5) {
                            Some((h, d)) if h[0] == 0 => (h, d),
                            _ => return Err(at(Error("not in the schema registry's format; leave out --registry if messages are bare Avro".into()))),
                        };
                        let id = u32::from_be_bytes([head[1], head[2], head[3], head[4]]);
                        if let std::collections::hash_map::Entry::Vacant(e) = schemas.entry(id) {
                            e.insert(r.fetch(id).map_err(at)?);
                        }
                        schemas[&id].decode(&mut data, rec, unknown).map_err(at)?
                    }
                };
                each(v).map_err(at)?;
            }
            if m.offset() + 1 >= high {
                break;
            }
        }
    }
    Ok(())
}
