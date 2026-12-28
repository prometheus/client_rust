use prometheus_client::encoding::EncodeLabelSet;
use prometheus_client::encoding::EncodeLabelValue;

// Unnamed struct fields: not supported by `EncodeLabelSet`.
#[derive(EncodeLabelSet)]
struct Unnamed(String);

// Unit struct: not supported by `EncodeLabelSet`.
#[derive(EncodeLabelSet)]
struct UnitStruct;

// Enum: not supported by `EncodeLabelSet`.
#[derive(EncodeLabelSet)]
enum NotAllowedSet {
    A,
    B,
}

// Unknown attribute: only `flatten` and `encode_with` are accepted.
#[derive(EncodeLabelSet)]
struct BadAttr {
    #[prometheus(unknown)]
    a: u64,
}

// `flatten` and `encode_with` exclude each other.
#[derive(EncodeLabelSet)]
struct FlattenAndEncodeWith {
    #[prometheus(flatten, encode_with = std::string::ToString::to_string)]
    a: u64,
}

// The same attribute twice.
#[derive(EncodeLabelSet)]
struct Duplicate {
    #[prometheus(encode_with = u64::to_string, encode_with = u64::to_string)]
    a: u64,
}

// `encode_with` needs a function path.
#[derive(EncodeLabelSet)]
struct MissingPath {
    #[prometheus(encode_with)]
    a: u64,
}

// The path is not a string.
#[derive(EncodeLabelSet)]
struct QuotedPath {
    #[prometheus(encode_with = "u64::to_string")]
    a: u64,
}

// Struct: not supported by `EncodeLabelValue` (only enums are).
#[derive(EncodeLabelValue)]
struct StructForValue;

// Union: not supported by either derive.
#[derive(EncodeLabelSet)]
union UnionSet {
    a: u32,
    b: f32,
}

fn main() {}
