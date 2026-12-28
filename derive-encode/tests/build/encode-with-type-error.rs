use prometheus_client::encoding::EncodeLabelSet;

fn length(value: &String) -> u64 {
    value.len() as u64
}

// The function does not take a reference to the type of the field.
#[derive(EncodeLabelSet)]
struct WrongArgument {
    #[prometheus(encode_with = length)]
    a: u64,
}

fn main() {}
