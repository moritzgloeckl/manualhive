//! The route table and the OpenAPI document built from it.
//!
//! Every route of the server is registered through [`Routes`], which hands
//! the method router to axum and records the path with its documented
//! operations. `GET /api/openapi.json` serializes that record with utoipa's
//! OpenAPI model, so a route cannot be added without appearing in the
//! document. Tests then probe the real router to check that the documented
//! methods are exactly the ones it answers.

use std::sync::OnceLock;

use axum::Router;
use axum::http::Method;
use axum::routing::MethodRouter;
use utoipa::openapi::path::{HttpMethod, OperationBuilder, ParameterBuilder, ParameterIn};
use utoipa::openapi::request_body::RequestBodyBuilder;
use utoipa::openapi::response::ResponseBuilder;
use utoipa::openapi::schema::{ObjectBuilder, Type};
use utoipa::openapi::security::{ApiKey, ApiKeyValue, Http, HttpAuthScheme, SecurityScheme};
use utoipa::openapi::{
    ComponentsBuilder, ContentBuilder, InfoBuilder, OpenApi, OpenApiBuilder, PathItem, Paths, Ref,
    Required, SecurityRequirement, Tag,
};

/// Who may call an operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// No authentication.
    Public,
    /// Any signed-in user (own data only).
    Signed,
    Reader,
    Editor,
    Admin,
    /// An API token of scope `mcp` as a Bearer token only, never the
    /// session cookie (the MCP endpoint).
    McpToken,
}

/// The request body an operation takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Body {
    None,
    Json,
    Multipart,
}

/// One documented operation (a method of a path).
#[derive(Debug, Clone)]
pub struct Op {
    pub method: Method,
    pub summary: &'static str,
    pub access: Access,
    pub body: Body,
    /// Query parameters: `(name, description)`.
    pub query: &'static [(&'static str, &'static str)],
    /// The success status.
    pub status: u16,
    /// Media type of the success response (`None`: no body).
    pub produces: Option<&'static str>,
    /// Further media types the success response can have.
    pub also_produces: &'static [&'static str],
    /// Also open to `home-assistant` scope tokens (the list is
    /// [`crate::auth::HOME_ASSISTANT_ROUTES`]).
    pub home_assistant: bool,
}

fn op(method: Method, summary: &'static str, access: Access) -> Op {
    let status = if method == Method::DELETE { 204 } else { 200 };
    Op {
        method,
        summary,
        access,
        body: Body::None,
        query: &[],
        status,
        produces: (status != 204).then_some("application/json"),
        also_produces: &[],
        home_assistant: false,
    }
}

pub fn get(summary: &'static str, access: Access) -> Op {
    op(Method::GET, summary, access)
}
pub fn post(summary: &'static str, access: Access) -> Op {
    op(Method::POST, summary, access)
}
pub fn put(summary: &'static str, access: Access) -> Op {
    op(Method::PUT, summary, access).json()
}
pub fn patch(summary: &'static str, access: Access) -> Op {
    op(Method::PATCH, summary, access).json()
}
pub fn delete(summary: &'static str, access: Access) -> Op {
    op(Method::DELETE, summary, access)
}

impl Op {
    pub fn json(mut self) -> Self {
        self.body = Body::Json;
        self
    }
    pub fn multipart(mut self) -> Self {
        self.body = Body::Multipart;
        self
    }
    pub fn no_body(mut self) -> Self {
        self.body = Body::None;
        self
    }
    pub fn query(mut self, q: &'static [(&'static str, &'static str)]) -> Self {
        self.query = q;
        self
    }
    /// Success status; 204 implies no response body.
    pub fn status(mut self, status: u16) -> Self {
        self.status = status;
        if status == 204 {
            self.produces = None;
        }
        self
    }
    pub fn produces(mut self, media_type: &'static str) -> Self {
        self.produces = Some(media_type);
        self
    }
    /// A success response in one of several media types (the first is the usual one).
    pub fn produces_any(mut self, media_types: &'static [&'static str]) -> Self {
        self.produces = media_types.first().copied();
        self.also_produces = media_types.get(1..).unwrap_or(&[]);
        self
    }
    /// Also open to `home-assistant` scope tokens (the Home Assistant
    /// integration).
    pub fn home_assistant(mut self) -> Self {
        self.home_assistant = true;
        self
    }
    /// `201 Created` with a JSON body.
    pub fn created(self) -> Self {
        self.status(201).produces("application/json")
    }
}

/// A registered path and its operations.
#[derive(Debug, Clone)]
pub struct RouteDoc {
    /// The full path as axum matches it (`/api/devices/{id}`).
    pub path: String,
    pub ops: Vec<Op>,
}

/// A router that records every route it registers.
pub struct Routes<S> {
    router: Router<S>,
    docs: Vec<RouteDoc>,
}

impl<S: Clone + Send + Sync + 'static> Default for Routes<S> {
    fn default() -> Self {
        Self::new()
    }
}

impl<S: Clone + Send + Sync + 'static> Routes<S> {
    pub fn new() -> Self {
        Routes {
            router: Router::new(),
            docs: Vec::new(),
        }
    }

    /// Registers `methods` at `path` and documents `ops` for it.
    pub fn route(mut self, path: &str, methods: MethodRouter<S>, ops: Vec<Op>) -> Self {
        assert!(
            !self.docs.iter().any(|d| d.path == path),
            "route {path} registered twice"
        );
        self.router = self.router.route(path, methods);
        self.docs.push(RouteDoc {
            path: path.to_owned(),
            ops,
        });
        self
    }

    pub fn merge(mut self, other: Routes<S>) -> Self {
        for d in &other.docs {
            assert!(
                !self.docs.iter().any(|x| x.path == d.path),
                "route {} registered twice",
                d.path
            );
        }
        self.router = self.router.merge(other.router);
        self.docs.extend(other.docs);
        self
    }

    /// The router and the recorded routes, paths prefixed with `prefix`
    /// (where the router will be nested).
    pub fn into_parts(self, prefix: &str) -> (Router<S>, Vec<RouteDoc>) {
        let docs = self
            .docs
            .into_iter()
            .map(|d| RouteDoc {
                path: format!("{prefix}{}", d.path),
                ops: d.ops,
            })
            .collect();
        (self.router, docs)
    }
}

/// Path parameter names of an axum path (`{id}`, `{*rest}`).
pub fn path_params(path: &str) -> Vec<&str> {
    path.split('/')
        .filter_map(|seg| seg.strip_prefix('{').and_then(|s| s.strip_suffix('}')))
        .map(|s| s.trim_start_matches('*'))
        .collect()
}

fn http_method(m: &Method) -> HttpMethod {
    match *m {
        Method::GET => HttpMethod::Get,
        Method::POST => HttpMethod::Post,
        Method::PUT => HttpMethod::Put,
        Method::PATCH => HttpMethod::Patch,
        Method::DELETE => HttpMethod::Delete,
        Method::HEAD => HttpMethod::Head,
        Method::OPTIONS => HttpMethod::Options,
        _ => HttpMethod::Trace,
    }
}

fn tag_of(path: &str) -> String {
    let rest = path
        .strip_prefix("/api/")
        .unwrap_or(path.trim_start_matches('/'));
    rest.split('/').next().unwrap_or("").to_owned()
}

const ERROR_SCHEMA: &str = "Error";
const COOKIE_AUTH: &str = "session";
const BEARER_AUTH: &str = "token";
const CSRF_HEADER: &str = "X-ManualHive-CSRF";

fn access_text(a: Access) -> &'static str {
    match a {
        Access::Public => "No authentication.",
        Access::Signed => "Any signed-in user.",
        Access::Reader => "Requires the reader role or higher.",
        Access::Editor => "Requires the editor role or higher.",
        Access::Admin => "Requires the admin role.",
        Access::McpToken => {
            "Requires an API token with the `mcp` scope as a Bearer token (a session cookie is \
             never accepted), or, when the admin turned it on, a request without credentials \
             from the home network. Off by default (404)."
        }
    }
}

fn error_response(description: &str) -> utoipa::openapi::Response {
    ResponseBuilder::new()
        .description(description)
        .content(
            "application/json",
            ContentBuilder::new()
                .schema(Some(Ref::from_schema_name(ERROR_SCHEMA)))
                .build(),
        )
        .build()
}

/// The OpenAPI 3.1 document of `routes`.
pub fn openapi_for(routes: &[RouteDoc]) -> OpenApi {
    let mut paths = Paths::new();
    let mut tags: Vec<String> = Vec::new();
    for route in routes {
        let tag = tag_of(&route.path);
        if !tags.contains(&tag) {
            tags.push(tag.clone());
        }
        let params = path_params(&route.path);
        for o in &route.ops {
            let unsafe_method = !matches!(o.method, Method::GET | Method::HEAD);
            let mut b = OperationBuilder::new()
                .tag(tag.clone())
                .summary(Some(o.summary))
                .description(Some(if o.home_assistant {
                    format!(
                        "{} Also open to API tokens with the `home-assistant` scope (the Home \
                         Assistant integration), which may use no other route.",
                        access_text(o.access)
                    )
                } else {
                    access_text(o.access).to_owned()
                }))
                .operation_id(Some(format!(
                    "{}{}",
                    o.method.as_str().to_ascii_lowercase(),
                    route
                        .path
                        .replace(['/', '{', '}', '.', '-', '*'], "_")
                        .trim_end_matches('_')
                )));
            for p in &params {
                b = b.parameter(
                    ParameterBuilder::new()
                        .name(*p)
                        .parameter_in(ParameterIn::Path)
                        .required(Required::True)
                        .schema(Some(ObjectBuilder::new().schema_type(Type::String))),
                );
            }
            for (name, description) in o.query {
                b = b.parameter(
                    ParameterBuilder::new()
                        .name(*name)
                        .parameter_in(ParameterIn::Query)
                        .required(Required::False)
                        .description(Some(*description))
                        .schema(Some(ObjectBuilder::new().schema_type(Type::String))),
                );
            }
            if unsafe_method && o.access != Access::McpToken {
                b = b.parameter(
                    ParameterBuilder::new()
                        .name(CSRF_HEADER)
                        .parameter_in(ParameterIn::Header)
                        .required(Required::False)
                        .description(Some(
                            "Any value. Required for unsafe requests authenticated by the \
                             session cookie (or without credentials) unless the Origin header \
                             matches; not needed with a Bearer token.",
                        ))
                        .schema(Some(ObjectBuilder::new().schema_type(Type::String))),
                );
            }
            match o.body {
                Body::None => {}
                Body::Json => {
                    b = b.request_body(Some(
                        RequestBodyBuilder::new()
                            .required(Some(Required::True))
                            .content(
                                "application/json",
                                ContentBuilder::new()
                                    .schema(Some(ObjectBuilder::new().schema_type(Type::Object)))
                                    .build(),
                            )
                            .build(),
                    ))
                }
                Body::Multipart => {
                    b = b.request_body(Some(
                        RequestBodyBuilder::new()
                            .required(Some(Required::True))
                            .content("multipart/form-data", ContentBuilder::new().build())
                            .build(),
                    ))
                }
            }
            let mut ok = ResponseBuilder::new().description("Success");
            if let Some(mt) = o.produces {
                ok = ok.content(mt, ContentBuilder::new().build());
                for mt in o.also_produces {
                    ok = ok.content(*mt, ContentBuilder::new().build());
                }
            }
            b = b.response(o.status.to_string(), ok.build());
            b = b.response("4XX", error_response("Client error"));
            b = b.response("5XX", error_response("Server error"));
            match o.access {
                Access::Public => {}
                Access::McpToken => {
                    b = b.security(SecurityRequirement::new(BEARER_AUTH, Vec::<String>::new()));
                }
                _ => {
                    b = b
                        .security(SecurityRequirement::new(COOKIE_AUTH, Vec::<String>::new()))
                        .security(SecurityRequirement::new(BEARER_AUTH, Vec::<String>::new()));
                }
            }
            paths.add_path_operation(&route.path, vec![http_method(&o.method)], b.build());
        }
        if route.ops.is_empty() {
            paths.paths.insert(route.path.clone(), PathItem::default());
        }
    }

    let error = ObjectBuilder::new()
        .schema_type(Type::Object)
        .property(
            "error",
            ObjectBuilder::new()
                .schema_type(Type::String)
                .description(Some("Machine-readable error code")),
        )
        .required("error")
        .property(
            "message",
            ObjectBuilder::new()
                .schema_type(Type::String)
                .description(Some("Human-readable message")),
        )
        .required("message");
    let components = ComponentsBuilder::new()
        .schema(ERROR_SCHEMA, error)
        .security_scheme(
            COOKIE_AUTH,
            SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::new(
                crate::auth::SESSION_COOKIE,
            ))),
        )
        .security_scheme(
            BEARER_AUTH,
            SecurityScheme::Http(Http::new(HttpAuthScheme::Bearer)),
        )
        .build();
    OpenApiBuilder::new()
        .info(
            InfoBuilder::new()
                .title("Manual Hive API")
                .version(manualhive_core::VERSION)
                .description(Some(
                    "JSON API of a Manual Hive server. Paths are relative to the server root \
                     (behind Home Assistant Ingress, to the ingress prefix). Errors are \
                     `{\"error\", \"message\"}`.",
                ))
                .build(),
        )
        .paths(paths)
        .components(Some(components))
        .tags(Some(tags.into_iter().map(|t| {
            let mut tag = Tag::new(t);
            tag.description = None;
            tag
        })))
        .build()
}

/// The server's OpenAPI document as JSON (built once).
pub fn openapi_json() -> &'static str {
    static DOC: OnceLock<String> = OnceLock::new();
    DOC.get_or_init(|| {
        openapi_for(&crate::route_table())
            .to_json()
            .expect("the OpenAPI document serializes")
    })
}
