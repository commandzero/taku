use std::collections::{BTreeMap, VecDeque};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::Duration;
use tiny_http::{Header, Response, Server};

#[derive(Clone, Debug)]
struct ScriptedResponse {
    status: u16,
    pub(super) body: String,
}

#[derive(Clone, Debug)]
pub(super) struct CapturedRequest {
    pub(super) method: String,
    pub(super) path: String,
    pub(super) body: String,
}

type ScriptedRoutes = Arc<Mutex<BTreeMap<(String, String), VecDeque<ScriptedResponse>>>>;

pub(super) struct ScriptedApi {
    pub(super) url: String,
    routes: ScriptedRoutes,
    pub(super) requests: Arc<Mutex<Vec<CapturedRequest>>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl ScriptedApi {
    pub(super) fn start() -> Self {
        let server = Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.server_addr());
        let mut initial_routes = BTreeMap::<(String, String), VecDeque<ScriptedResponse>>::new();
        initial_routes.insert(
            ("GET".into(), "/".into()),
            VecDeque::from([ScriptedResponse {
                status: 200,
                body: r#"{"version":{"number":"9.1.0"}}"#.into(),
            }]),
        );
        let routes = Arc::new(Mutex::new(initial_routes));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let scripted = routes.clone();
        let captured = requests.clone();
        let stopping = stop.clone();
        let thread = thread::spawn(move || {
            while !stopping.load(Ordering::Relaxed) {
                let Some(mut request) = server.recv_timeout(Duration::from_millis(50)).unwrap()
                else {
                    continue;
                };
                let mut body = String::new();
                request.as_reader().read_to_string(&mut body).unwrap();
                let method = request.method().as_str().to_owned();
                let path = request.url().to_owned();
                captured.lock().unwrap().push(CapturedRequest {
                    method: method.clone(),
                    path: path.clone(),
                    body,
                });
                let response = {
                    let mut routes = scripted.lock().unwrap();
                    let queue = routes
                        .get_mut(&(method, path))
                        .expect("unexpected scripted API request");
                    if queue.len() > 1 {
                        queue.pop_front().unwrap()
                    } else {
                        queue.front().unwrap().clone()
                    }
                };
                request
                    .respond(
                        Response::from_string(response.body)
                            .with_status_code(response.status)
                            .with_header(
                                Header::from_bytes("content-type", "application/json").unwrap(),
                            ),
                    )
                    .unwrap();
            }
        });
        Self {
            url,
            routes,
            requests,
            stop,
            thread: Some(thread),
        }
    }

    pub(super) fn respond(&self, method: &str, path: &str, status: u16, body: &str) {
        self.routes
            .lock()
            .unwrap()
            .entry((method.into(), path.into()))
            .or_default()
            .push_back(ScriptedResponse {
                status,
                body: body.into(),
            });
    }
}

impl Drop for ScriptedApi {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.take().unwrap().join().unwrap();
    }
}

pub(super) struct FakeEnrichApi {
    pub(super) url: String,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl FakeEnrichApi {
    pub(super) fn start() -> Self {
        let server = Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.server_addr());
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let thread = thread::spawn(move || {
            while !stopping.load(Ordering::Relaxed) {
                let Some(request) = server.recv_timeout(Duration::from_millis(50)).unwrap() else {
                    continue;
                };
                let body = r#"{
  "policies": [
    {
      "config": {
        "match": {
          "name": "users",
          "indices": ["users"],
          "match_field": "email",
          "enrich_fields": ["full_name"],
          "elasticsearch_version": "9.1.0"
        }
      }
    },
    {
      "config": {
        "geo_match": {
          "name": "places",
          "indices": ["places"],
          "match_field": "location",
          "enrich_fields": ["region"],
          "elasticsearch_version": "9.1.0"
        }
      }
    }
  ]
}"#;
                let response_body = if request.url() == "/" {
                    r#"{"version":{"number":"9.1.0"}}"#
                } else {
                    body
                };
                let response = Response::from_string(response_body)
                    .with_header(Header::from_bytes("content-type", "application/json").unwrap());
                request.respond(response).unwrap();
            }
        });
        Self {
            url,
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for FakeEnrichApi {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.take().unwrap().join().unwrap();
    }
}
