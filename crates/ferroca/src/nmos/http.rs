//! The HTTP that both APIs are served by, and that a registry is spoken to by.

use super::connection::{Connection, Failure};
use super::describe::ROOT;
use super::resource::Kind;
use super::{Shared, rtp};
use crate::Clock;
use alloc::string::{String, ToString};
use alloc::{format, vec, vec::Vec};
use core::net::SocketAddr;
use core::pin::pin;
use core::time::Duration;
use edge_http::io::{Body, Error, server};
use edge_http::{ConnectionType, Method, RequestHeaders, ResponseHeaders};
use embedded_io_async::{Read, Write};
use futures_util::future::{Either, select};
use serde_json::{Value, json};

/// For all of a request's headers, or a response's.
const HEADERS_LEN: usize = 4096;
const MAX_HEADERS: usize = 48;
/// The longest that a request's body may be. That of a bulk request has an SDP for each receiver.
const MAX_BODY_LEN: usize = 256 * 1024;
/// How long a client may take to ask for something, or to take the answer.
const CLIENT_TIMEOUT: Duration = Duration::from_secs(15);

/// Who an NMOS request came from, for [`Request::controller`](crate::Request::controller).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Client(pub SocketAddr);

/// What `future` returns, unless it takes too long.
pub(super) async fn within<T>(
    limit: Duration,
    clock: &impl Clock,
    future: impl Future<Output = T>,
) -> Option<T> {
    match select(pin!(future), pin!(clock.sleep(limit))).await {
        Either::Left((result, _)) => Some(result),
        Either::Right(_) => None,
    }
}

struct Response {
    code: u16,
    content_type: &'static str,
    body: Vec<u8>,
    /// The methods that there are, where that is of interest.
    allow: Option<&'static str>,
}

impl Response {
    fn json(code: u16, body: &Value) -> Self {
        Self {
            code,
            content_type: "application/json",
            body: body.to_string().into_bytes(),
            allow: None,
        }
    }
}

impl From<Failure> for Response {
    fn from(failure: Failure) -> Self {
        Self::json(failure.code, &failure.json())
    }
}

fn reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Content Too Large",
        423 => "Locked",
        501 => "Not Implemented",
        _ => "Internal Server Error",
    }
}

/// What a path leads to.
enum Route<'a> {
    /// The next part of each path that starts with this one.
    List(Vec<String>),
    /// IS-04's resources.
    Node,
    All(Kind),
    One(Kind, &'a str),
    /// What IS-05 has taken the place of.
    Target,
    Constraints(&'a Connection),
    Staged(&'a Connection),
    Active(&'a Connection),
    TransportFile(&'a Connection),
    TransportType,
    Bulk(Kind),
}

impl Route<'_> {
    fn allow(&self) -> &'static str {
        match self {
            Self::Staged(_) => "GET, HEAD, OPTIONS, PATCH",
            Self::Bulk(_) => "OPTIONS, POST",
            Self::Target => "OPTIONS, PUT",
            _ => "GET, HEAD, OPTIONS",
        }
    }
}

fn list(names: &[&str]) -> Route<'static> {
    Route::List(names.iter().map(|name| format!("{name}/")).collect())
}

/// The senders or receivers that a path names.
fn side(name: &str) -> Option<Kind> {
    let sides = [Kind::Sender, Kind::Receiver];
    sides.into_iter().find(|kind| kind.plural() == name)
}

impl Shared {
    fn route<'a>(&'a self, path: &'a str) -> Option<Route<'a>> {
        let path = path.split(['?', '#']).next()?;
        // with a slash at the end, or without
        let path = path.strip_prefix('/')?;
        let path = path.strip_suffix('/').unwrap_or(path);
        let parts = Vec::from_iter(path.split('/'));
        let resources = Kind::ALL.into_iter().filter(|kind| *kind != Kind::Node);
        Some(match &parts[..] {
            [""] => list(&[ROOT]),
            [ROOT] => list(&["connection", "node"]),
            [ROOT, "node"] => list(&["v1.3"]),
            [ROOT, "node", "v1.3"] => {
                let names = resources.map(Kind::plural);
                list(&Vec::from_iter(core::iter::once("self").chain(names)))
            }
            [ROOT, "node", "v1.3", "self"] => Route::Node,
            [ROOT, "node", "v1.3", "receivers", id, "target"] => {
                self.connection(Kind::Receiver, id)?;
                Route::Target
            }
            [ROOT, "node", "v1.3", kind, rest @ ..] => {
                let mut resources = resources;
                let kind = resources.find(|known| known.plural() == *kind)?;
                match rest {
                    [] => Route::All(kind),
                    [id] => Route::One(kind, id),
                    _ => return None,
                }
            }
            [ROOT, "connection"] => list(&["v1.1", "v1.2"]),
            [ROOT, "connection", "v1.1" | "v1.2", rest @ ..] => match rest {
                [] => list(&["bulk", "single"]),
                ["bulk" | "single"] => list(&["senders", "receivers"]),
                ["bulk", kind] => Route::Bulk(side(kind)?),
                ["single", kind] => {
                    let kind = side(kind)?;
                    let all = self.connections.iter().filter(|one| one.kind == kind);
                    Route::List(all.map(|one| format!("{}/", one.id)).collect())
                }
                ["single", kind, id, rest @ ..] => {
                    let connection = self.connection(side(kind)?, id)?;
                    let is_sender = connection.kind == Kind::Sender;
                    match rest {
                        [] if is_sender => list(&[
                            "constraints",
                            "staged",
                            "active",
                            "transportfile",
                            "transporttype",
                        ]),
                        [] => list(&["constraints", "staged", "active", "transporttype"]),
                        ["constraints"] => Route::Constraints(connection),
                        ["staged"] => Route::Staged(connection),
                        ["active"] => Route::Active(connection),
                        ["transporttype"] => Route::TransportType,
                        ["transportfile"] if is_sender => Route::TransportFile(connection),
                        _ => return None,
                    }
                }
                _ => return None,
            },
            _ => return None,
        })
    }

    async fn answer(
        &self,
        (method, path): (Method, &str),
        body: &[u8],
        client: &Client,
        clock: &impl Clock,
    ) -> Result<Response, Failure> {
        let not_found = || Failure::new(404, "There is nothing here");
        let read = || {
            serde_json::from_slice::<Value>(body).map_err(|error| Failure {
                debug: Some(error.to_string()),
                ..Failure::invalid("The request is not JSON")
            })
        };
        let route = self.route(path).ok_or_else(not_found)?;
        let ok = |body: &Value| Ok(Response::json(200, body));
        match (method, &route) {
            (Method::Options, _) => Ok(Response {
                allow: Some(route.allow()),
                ..Response::json(200, &json!({}))
            }),
            (Method::Patch, Route::Staged(connection)) => {
                let (code, staged) = self.stage(connection, read()?, client, clock).await?;
                Ok(Response::json(code, &staged))
            }
            (Method::Post, Route::Bulk(kind)) => {
                ok(&self.stage_all(*kind, read()?, client, clock).await?)
            }
            (Method::Put, Route::Target) => Err(Failure::new(
                501,
                "Receivers are connected with the Connection API",
            )),
            (Method::Get | Method::Head, route) => match route {
                Route::List(names) => ok(&json!(names)),
                Route::Node => ok(&(self.store.borrow())
                    .get(&(Kind::Node, self.ids.node.clone()))
                    .ok_or_else(not_found)?),
                Route::All(kind) => ok(&Value::Array(self.store.borrow().all(*kind))),
                Route::One(kind, id) => ok(&(self.store.borrow())
                    .get(&(*kind, String::from(*id)))
                    .ok_or_else(not_found)?),
                Route::Constraints(connection) => ok(&self.constraints_json(connection)),
                Route::Staged(connection) => ok(&self.staged_json(connection).await),
                Route::Active(connection) => ok(&self.active_json(connection)),
                Route::TransportType => ok(&json!(rtp::TRANSPORT)),
                Route::TransportFile(connection) => {
                    let sdp = self.transport_file(connection.endpoint);
                    let sdp = sdp.ok_or_else(|| Failure::new(404, "The sender is not active"))?;
                    Ok(Response {
                        content_type: rtp::SDP_TYPE,
                        body: sdp.into_bytes(),
                        ..Response::json(200, &Value::Null)
                    })
                }
                Route::Bulk(_) | Route::Target => Ok(not_allowed(route)),
            },
            (_, route) => Ok(not_allowed(route)),
        }
    }

    /// Stages something for each of several senders or receivers. That one fails is no reason
    /// not to do the others.
    async fn stage_all(
        &self,
        kind: Kind,
        body: Value,
        client: &Client,
        clock: &impl Clock,
    ) -> Result<Value, Failure> {
        let Value::Array(items) = body else {
            return Err(Failure::invalid("The request has to be an array"));
        };
        let mut requests = Vec::new();
        for mut item in items {
            let known = item.as_object_mut().filter(|item| item.len() == 2);
            let known = known.and_then(|item| Some((item.remove("id")?, item.remove("params")?)));
            match known {
                Some((Value::String(id), params)) => requests.push((id, params)),
                _ => {
                    return Err(Failure::invalid(
                        "Each element has to have an `id` and `params`, and nothing else",
                    ));
                }
            }
        }
        let mut results = Vec::new();
        for (id, params) in requests {
            let done = match self.connection(kind, &id) {
                Some(connection) => self.stage(connection, params, client, clock).await,
                None => {
                    let name = kind.name();
                    Err(Failure::new(404, format!("There is no such {name}")))
                }
            };
            let mut result = match done {
                Ok((code, _)) => json!({ "code": code }),
                Err(failure) => failure.json(),
            };
            result["id"] = id.into();
            results.push(result);
        }
        Ok(Value::Array(results))
    }
}

fn not_allowed(route: &Route<'_>) -> Response {
    Response {
        allow: Some(route.allow()),
        ..Failure::new(405, "This cannot be done here").into()
    }
}

/// Reads all of a body, unless it is longer than `limit`.
async fn read_body<R: Read>(
    body: &mut Body<'_, R>,
    limit: usize,
) -> Result<Option<Vec<u8>>, Error<R::Error>> {
    let mut all = Vec::new();
    let mut part = vec![0; 1024];
    loop {
        match body.read(&mut part).await? {
            0 => return Ok(Some(all)),
            len if all.len() + len > limit => return Ok(None),
            len => all.extend_from_slice(&part[..len]),
        }
    }
}

/// Serves one client's requests, one after another.
pub(super) async fn serve<S: Read + Write>(
    shared: &Shared,
    mut stream: S,
    client: Client,
    clock: &impl Clock,
) {
    let mut buffer = vec![0; HEADERS_LEN];
    loop {
        let connection = server::Connection::<_, MAX_HEADERS>::new(&mut buffer, &mut stream);
        let mut connection = match within(CLIENT_TIMEOUT, clock, connection).await {
            Some(Ok(connection)) => connection,
            None | Some(Err(Error::Io(_) | Error::ConnectionClosed)) => return,
            // it is not known where the next request would start
            Some(Err(_)) => {
                let refusal = b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\
                    Content-Length: 0\r\n\r\n";
                within(CLIENT_TIMEOUT, clock, stream.write_all(refusal)).await;
                return;
            }
        };
        let (headers, body) = connection.split();
        let (method, path) = (headers.method, String::from(headers.path));
        let body = read_body(body, MAX_BODY_LEN);
        let is_too_long;
        let response = match within(CLIENT_TIMEOUT, clock, body).await {
            None | Some(Err(_)) => return,
            Some(Ok(None)) => {
                is_too_long = true;
                Failure::new(413, "The request is too long").into()
            }
            Some(Ok(Some(body))) => {
                is_too_long = false;
                let answer = shared.answer((method, &path), &body, &client, clock);
                answer.await.unwrap_or_else(Response::from)
            }
        };
        let sent = within(CLIENT_TIMEOUT, clock, async {
            send(&mut connection, method, &response, is_too_long).await
        });
        if !matches!(sent.await, Some(Ok(()))) || connection.needs_close() {
            return;
        }
    }
}

async fn send<S: Read + Write, const N: usize>(
    connection: &mut server::Connection<'_, S, N>,
    method: Method,
    response: &Response,
    is_last: bool,
) -> Result<(), Error<S::Error>> {
    let len = response.body.len().to_string();
    let allow = response.allow.unwrap_or("GET, HEAD, OPTIONS, PATCH, POST");
    let mut headers = vec![
        ("Content-Type", response.content_type),
        ("Content-Length", &len),
        // what is here changes, and a client is not to connect to what was
        ("Cache-Control", "no-cache"),
        // which IS-04 and IS-05 require, for controllers that are web pages
        ("Access-Control-Allow-Origin", "*"),
    ];
    if response.allow.is_some() {
        headers.push(("Allow", allow));
    }
    if method == Method::Options {
        headers.extend([
            ("Access-Control-Allow-Methods", allow),
            ("Access-Control-Allow-Headers", "Content-Type, Accept"),
            ("Access-Control-Max-Age", "3600"),
        ]);
    }
    if is_last {
        headers.push(("Connection", "close"));
    }
    connection
        .initiate_response(response.code, Some(reason(response.code)), &headers)
        .await?;
    if method != Method::Head {
        connection.write_all(&response.body).await?;
    }
    connection.complete().await?;
    connection.flush().await
}

/// What a server answered.
pub(super) struct Answer {
    pub(super) code: u16,
    pub(super) location: Option<String>,
}

/// Makes the only request of a connection.
pub(super) async fn request<S: Read + Write>(
    mut stream: S,
    host: &str,
    (method, path): (Method, &str),
    body: Option<&Value>,
) -> Result<Answer, Error<S::Error>> {
    let body = body.map(Value::to_string).unwrap_or_default();
    let len = body.len().to_string();
    let mut request = RequestHeaders::<8>::new();
    request.method = method;
    request.path = path;
    request.headers.set("Host", host);
    request.headers.set("Connection", "close");
    request.headers.set("Content-Length", &len);
    if !body.is_empty() {
        request.headers.set("Content-Type", "application/json");
    }
    request.send(false, &mut stream).await?;
    stream.write_all(body.as_bytes()).await.map_err(Error::Io)?;
    stream.flush().await.map_err(Error::Io)?;

    let mut buffer = vec![0; HEADERS_LEN];
    let mut response = ResponseHeaders::<MAX_HEADERS>::new();
    let (rest, len) = response.receive(&mut buffer, &mut stream, true).await?;
    // so that the server is not cut off before it has said everything
    if let Ok((_, body_type)) = response.resolve::<S::Error>(ConnectionType::Close) {
        let mut body = Body::new(body_type, rest, len, &mut stream);
        let _ = read_body(&mut body, MAX_BODY_LEN).await;
    }
    Ok(Answer {
        code: response.code,
        location: response.headers.get("Location").map(String::from),
    })
}
