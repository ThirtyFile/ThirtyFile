//! Describes an operation's request and answer from the types of its handler, so that the description can't say
//! something else than what the handler reads and answers.

use std::future::Future;

use axum::{
    Json,
    body::{Body, Bytes},
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::Response,
};
use schemars::{JsonSchema, SchemaGenerator, generate::SchemaSettings};
use serde_json::{Value, json};

use crate::{
    auth::{Admin, User},
    error::AppResult,
    state::AppState,
};

/// Where the schemas of named types are in the document
pub const SCHEMAS: &str = "#/components/schemas/";

/// The schemas of the named types, collected apart for what is read and what is answered: the two can differ (a field
/// with a default may be left out of a request, and is always in an answer)
pub struct Schemas {
    pub read: SchemaGenerator,
    pub answered: SchemaGenerator,
}

impl Schemas {
    pub fn new() -> Schemas {
        Schemas { read: Self::settings().for_deserialize().into_generator(), answered: Self::settings().for_serialize().into_generator() }
    }

    fn settings() -> SchemaSettings {
        SchemaSettings::draft2020_12().with(|s| {
            s.definitions_path = "/components/schemas".into();
            s.meta_schema = None;
        })
    }
}

/// What a handler takes and gives
#[derive(Default, Debug)]
pub struct Description {
    /// The types of the path's parameters, in the order they appear
    pub path: Vec<Value>,
    /// The parameters of the query: name, whether it must be given, and its type
    pub query: Vec<(String, bool, Value)>,
    /// The schema of a JSON request body
    pub json: Option<Value>,
    /// Takes a body that isn't JSON
    pub raw: bool,
    pub answer: Answer,
}

#[derive(Default, Debug)]
pub enum Answer {
    /// JSON of this schema
    Json(Value),
    /// Only a status
    Nothing,
    /// A response the handler builds itself
    #[default]
    Other,
}

/// A handler as the registry names it
#[derive(Debug)]
pub struct Handler {
    pub name: &'static str,
    pub describe: fn(&mut Schemas) -> Description,
}

macro_rules! handler {
    ($($path:ident)::+) => {
        $crate::operations::describe::Handler {
            name: stringify!($($path)::+),
            describe: |schemas| $crate::operations::describe::Signature::describe(&$($path)::+, schemas),
        }
    };
}
pub(super) use handler;

/// One argument of a handler
pub trait Part {
    fn describe(_into: &mut Description, _schemas: &mut Schemas) {}
}

impl Part for State<AppState> {}
impl Part for User {}
impl Part for Admin {}
impl Part for HeaderMap {}
impl Part for axum::extract::ConnectInfo<std::net::SocketAddr> {}

impl Part for Bytes {
    fn describe(into: &mut Description, _: &mut Schemas) {
        into.raw = true;
    }
}

impl Part for Body {
    fn describe(into: &mut Description, _: &mut Schemas) {
        into.raw = true;
    }
}

/// The whole schema of a type, written out where it is used
fn inline<T: JsonSchema>() -> Value {
    let settings = Schemas::settings().for_deserialize().with(|s| s.inline_subschemas = true);
    settings.into_generator().into_root_schema_for::<T>().to_value()
}

impl<T: JsonSchema> Part for Path<T> {
    fn describe(into: &mut Description, _: &mut Schemas) {
        let schema = inline::<T>();
        into.path = match schema.get("prefixItems").and_then(Value::as_array) {
            Some(each) => each.clone(),
            None => {
                let mut one = schema;
                if let Some(one) = one.as_object_mut() {
                    one.remove("title");
                }
                vec![one]
            }
        };
    }
}

impl<T: JsonSchema> Part for Query<T> {
    fn describe(into: &mut Description, _: &mut Schemas) {
        let schema = inline::<T>();
        let required: Vec<&str> = schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        let properties = schema["properties"].as_object().expect("a query is a struct");
        into.query = properties.iter().map(|(name, schema)| (name.clone(), required.contains(&name.as_str()), schema.clone())).collect();
    }
}

impl<T: JsonSchema> Part for Json<T> {
    fn describe(into: &mut Description, schemas: &mut Schemas) {
        into.json = Some(schemas.read.subschema_for::<T>().to_value());
    }
}

/// What a handler returns
pub trait Returns {
    fn describe(_schemas: &mut Schemas) -> Answer {
        Answer::Other
    }
}

impl Returns for Response {}
impl Returns for AppResult<Response> {}

impl Returns for AppResult<StatusCode> {
    fn describe(_: &mut Schemas) -> Answer {
        Answer::Nothing
    }
}

impl<T: JsonSchema> Returns for AppResult<Json<T>> {
    fn describe(schemas: &mut Schemas) -> Answer {
        Answer::Json(schemas.answered.subschema_for::<T>().to_value())
    }
}

impl<T: JsonSchema> Returns for Json<T> {
    fn describe(schemas: &mut Schemas) -> Answer {
        Answer::Json(schemas.answered.subschema_for::<T>().to_value())
    }
}

/// A handler: a function of the arguments `Args`
pub trait Signature<Args> {
    fn describe(&self, schemas: &mut Schemas) -> Description;
}

macro_rules! signature {
    ($($arg:ident),*) => {
        impl<Function, Fut, $($arg: Part),*> Signature<($($arg,)*)> for Function
        where
            Function: Fn($($arg),*) -> Fut,
            Fut: Future,
            Fut::Output: Returns,
        {
            fn describe(&self, schemas: &mut Schemas) -> Description {
                #[allow(unused_mut, reason = "a handler without arguments describes none")]
                let mut description = Description::default();
                $($arg::describe(&mut description, schemas);)*
                description.answer = <Fut::Output as Returns>::describe(schemas);
                description
            }
        }
    };
}
signature!();
signature!(A);
signature!(A, B);
signature!(A, B, C);
signature!(A, B, C, D);
signature!(A, B, C, D, E);

/// The error answer of every operation
pub fn error_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "error": { "type": "string", "description": "What went wrong, in English" },
            "code": { "type": "string", "description": "A name for programs, on some errors" }
        },
        "required": ["error"]
    })
}
