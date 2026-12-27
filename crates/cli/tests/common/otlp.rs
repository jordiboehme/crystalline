//! A receiver for the metrics a daemon sends (OTLP over HTTP with protobuf),
//! for tests with a real `crystalline serve`. It keeps every byte it got, so
//! a test can also show what is never sent.
#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::common::v1::{KeyValue, any_value};
use opentelemetry_proto::tonic::metrics::v1::{metric, number_data_point};
use prost::Message;

/// What the receiver does with a request.
#[derive(Debug, Clone, Copy)]
pub enum Behaviour {
    /// Answers 200 at once.
    Take,
    /// Nothing listens on the port, so every connection is refused.
    Refuse,
    /// Reads the request and never answers.
    Hang,
    /// Answers 200 after this time.
    Slow(Duration),
}

/// One point as it was sent.
#[derive(Debug, Clone, PartialEq)]
pub struct Point {
    /// The value, or the sum of a histogram.
    pub value: f64,
    /// How many values a histogram holds, 1 for every other kind.
    pub count: u64,
    pub tags: BTreeMap<String, String>,
}

#[derive(Default)]
struct Got {
    raw: Vec<u8>,
    bodies: Vec<Vec<u8>>,
}

/// It listens until the test process ends.
pub struct Receiver {
    addr: SocketAddr,
    got: Arc<Mutex<Got>>,
    /// Keeps the port of [`Behaviour::Refuse`] taken without listening.
    _taken: Option<tokio::net::TcpSocket>,
}

impl Receiver {
    pub fn start(behaviour: Behaviour) -> Receiver {
        let any = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
        let got = Arc::new(Mutex::new(Got::default()));
        if let Behaviour::Refuse = behaviour {
            let taken = tokio::net::TcpSocket::new_v4().unwrap();
            taken.bind(any).unwrap();
            return Receiver {
                addr: taken.local_addr().unwrap(),
                got,
                _taken: Some(taken),
            };
        }
        let listener = TcpListener::bind(any).unwrap();
        let addr = listener.local_addr().unwrap();
        let shared = Arc::clone(&got);
        std::thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                let got = Arc::clone(&shared);
                std::thread::spawn(move || answer(stream, behaviour, &got));
            }
        });
        Receiver {
            addr,
            got,
            _taken: None,
        }
    }

    /// The value for `OTEL_EXPORTER_OTLP_ENDPOINT`.
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// How many whole requests arrived, answered or not.
    pub fn requests(&self) -> usize {
        self.got.lock().unwrap().bodies.len()
    }

    /// Every byte that arrived, the heads of the requests too.
    pub fn raw(&self) -> Vec<u8> {
        self.got.lock().unwrap().raw.clone()
    }

    /// The points of the metric `name`, in the order they arrived. Unless the
    /// daemon sends `delta`, a sending repeats the total of the one before.
    pub fn points(&self, name: &str) -> Vec<Point> {
        self.sent()
            .into_iter()
            .flat_map(|request| request.resource_metrics)
            .flat_map(|resource| resource.scope_metrics)
            .flat_map(|scope| scope.metrics)
            .filter(|metric| metric.name == name)
            .filter_map(|metric| metric.data)
            .flat_map(points_of)
            .collect()
    }

    /// The names of all metrics that arrived.
    pub fn names(&self) -> BTreeSet<String> {
        self.sent()
            .into_iter()
            .flat_map(|request| request.resource_metrics)
            .flat_map(|resource| resource.scope_metrics)
            .flat_map(|scope| scope.metrics)
            .map(|metric| metric.name)
            .collect()
    }

    /// Everything that was sent, read from the protobuf and written as text.
    pub fn text(&self) -> String {
        format!("{:?}", self.sent())
    }

    /// The attributes of the sender in the newest request.
    pub fn resource(&self) -> BTreeMap<String, String> {
        self.sent()
            .pop()
            .and_then(|mut request| request.resource_metrics.pop())
            .and_then(|metrics| metrics.resource)
            .map(|resource| tags(resource.attributes))
            .unwrap_or_default()
    }

    fn sent(&self) -> Vec<ExportMetricsServiceRequest> {
        let bodies = self.got.lock().unwrap().bodies.clone();
        bodies
            .iter()
            .map(|body| {
                ExportMetricsServiceRequest::decode(body.as_slice())
                    .expect("the body is an OTLP metrics request")
            })
            .collect()
    }
}

fn answer(mut stream: TcpStream, behaviour: Behaviour, got: &Mutex<Got>) -> std::io::Result<()> {
    let mut pending = Vec::new();
    loop {
        let mut chunk = [0; 8192];
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            return Ok(());
        }
        pending.extend_from_slice(&chunk[..read]);
        let body = take_body(&mut pending);
        let whole = body.is_some();
        {
            let mut got = got.lock().unwrap();
            got.raw.extend_from_slice(&chunk[..read]);
            got.bodies.extend(body);
        }
        if !whole {
            continue;
        }
        match behaviour {
            Behaviour::Take | Behaviour::Refuse => {}
            Behaviour::Hang => loop {
                std::thread::park();
            },
            Behaviour::Slow(time) => std::thread::sleep(time),
        }
        stream.write_all(
            b"HTTP/1.1 200 OK\r\ncontent-type: application/x-protobuf\r\ncontent-length: 0\r\n\r\n",
        )?;
    }
}

/// The body of the request in `pending` once it is whole, taken out of it.
/// The client waits for each answer, so there is never a second request.
fn take_body(pending: &mut Vec<u8>) -> Option<Vec<u8>> {
    const END: &[u8] = b"\r\n\r\n";
    let head = pending.windows(END.len()).position(|part| part == END)? + END.len();
    let length: usize = String::from_utf8_lossy(&pending[..head])
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .map(|(_, length)| length.trim().parse().unwrap())
        .expect("the request says how long its body is");
    if pending.len() < head + length {
        return None;
    }
    let body = pending[head..head + length].to_vec();
    pending.clear();
    Some(body)
}

fn points_of(data: metric::Data) -> Vec<Point> {
    let numbers = match data {
        metric::Data::Gauge(gauge) => gauge.data_points,
        metric::Data::Sum(sum) => sum.data_points,
        metric::Data::Histogram(histogram) => {
            return histogram
                .data_points
                .into_iter()
                .map(|point| Point {
                    value: point.sum.unwrap_or_default(),
                    count: point.count,
                    tags: tags(point.attributes),
                })
                .collect();
        }
        other => panic!("no metric of ours is of this kind: {other:?}"),
    };
    numbers
        .into_iter()
        .map(|point| Point {
            value: match point.value {
                Some(number_data_point::Value::AsDouble(value)) => value,
                Some(number_data_point::Value::AsInt(value)) => value as f64,
                None => panic!("a point without a value"),
            },
            count: 1,
            tags: tags(point.attributes),
        })
        .collect()
}

fn tags(attributes: Vec<KeyValue>) -> BTreeMap<String, String> {
    attributes
        .into_iter()
        .map(|tag| {
            let value = match tag.value.and_then(|value| value.value) {
                Some(any_value::Value::StringValue(text)) => text,
                Some(any_value::Value::IntValue(number)) => number.to_string(),
                other => panic!("{} has a value of another kind: {other:?}", tag.key),
            };
            (tag.key, value)
        })
        .collect()
}
