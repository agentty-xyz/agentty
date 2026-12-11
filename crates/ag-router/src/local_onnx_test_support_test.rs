//! A tiny BERT-shaped ONNX model and tokenizer, on disk with their checksums,
//! for the suites that load a model. The model's "last hidden state" of a
//! token is the token's row of its table.

use std::path::Path;

use prost::Message;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tract_onnx::pb::tensor_proto::DataType;
use tract_onnx::pb::tensor_shape_proto::{Dimension, dimension};
use tract_onnx::pb::type_proto::{self, Value as TypeValue};
use tract_onnx::pb::{
    AttributeProto, GraphProto, ModelProto, NodeProto, OperatorSetIdProto, TensorProto,
    TensorShapeProto, TypeProto, ValueInfoProto, attribute_proto,
};

use crate::local_onnx::LocalOnnxFiles;

/// The fixture's vocabulary: `[UNK]` is 1, `[CLS]` 2, and `[SEP]` 3.
pub(crate) const VOCABULARY: [&str; 7] =
    ["[PAD]", "[UNK]", "[CLS]", "[SEP]", "plan", "search", "##es"];

/// The model's inputs, in order.
pub(crate) const INPUTS: [&str; 2] = ["input_ids", "attention_mask"];

/// The first four numbers of each token's row; `[UNK]` points along the
/// third axis, `plan` along the first, `search` the second, and `##es` the
/// fourth. `[CLS]` and `[SEP]` are zero.
const ROWS: [[f32; 4]; 7] = [
    [0.0, 0.0, 0.0, 0.0],
    [0.0, 0.0, 5.0, 0.0],
    [0.0, 0.0, 0.0, 0.0],
    [0.0, 0.0, 0.0, 0.0],
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 3.0, 0.0, 0.0],
    [0.0, 0.0, 0.0, 4.0],
];

/// Returns the `tokenizer.json` content of `vocabulary`, whose ids are the
/// positions, with words of at most 12 characters.
pub(crate) fn tokenizer_value(vocabulary: &[&str]) -> Value {
    let vocab: serde_json::Map<String, Value> = vocabulary
        .iter()
        .enumerate()
        .map(|(id, token)| ((*token).to_owned(), json!(id)))
        .collect();

    json!({
        "version": "1.0",
        "normalizer": {
            "type": "BertNormalizer",
            "clean_text": true,
            "handle_chinese_chars": true,
            "strip_accents": null,
            "lowercase": true
        },
        "pre_tokenizer": { "type": "BertPreTokenizer" },
        "model": {
            "type": "WordPiece",
            "unk_token": "[UNK]",
            "continuing_subword_prefix": "##",
            "max_input_chars_per_word": 12,
            "vocab": vocab
        }
    })
}

/// Returns the fixture's `tokenizer.json`.
pub(crate) fn tokenizer_json() -> Vec<u8> {
    tokenizer_value(&VOCABULARY).to_string().into_bytes()
}

/// Returns a tensor type of `element` with `dimensions`.
fn tensor_type(element: DataType, dimensions: &[dimension::Value]) -> TypeProto {
    TypeProto {
        value: Some(TypeValue::TensorType(type_proto::Tensor {
            elem_type: element as i32,
            shape: Some(TensorShapeProto {
                dim: dimensions
                    .iter()
                    .map(|value| Dimension {
                        value: Some(value.clone()),
                        ..Dimension::default()
                    })
                    .collect(),
            }),
        })),
        ..TypeProto::default()
    }
}

/// Returns a graph value named `name`.
fn value_info(name: &str, element: DataType, dimensions: &[dimension::Value]) -> ValueInfoProto {
    ValueInfoProto {
        name: name.to_owned(),
        r#type: Some(tensor_type(element, dimensions)),
        ..ValueInfoProto::default()
    }
}

/// Wraps `graph` in a model of the opset the fixtures use.
fn model_of(graph: GraphProto) -> Vec<u8> {
    ModelProto {
        ir_version: 8,
        opset_import: vec![OperatorSetIdProto {
            domain: String::new(),
            version: 13,
        }],
        graph: Some(graph),
        ..ModelProto::default()
    }
    .encode_to_vec()
}

/// Returns an ONNX model with `inputs`, each an `INT64` of shape
/// `[1, sequence]`, whose output gathers the rows of `table`, of shape
/// `table_shape`, at the first input's ids, `op_type` naming the operator
/// that does it.
pub(crate) fn onnx_model_with(
    op_type: &str,
    inputs: &[&str],
    table_shape: &[i64],
    table: &[f32],
) -> Vec<u8> {
    let sequence = [
        dimension::Value::DimValue(1),
        dimension::Value::DimParam("sequence".to_owned()),
    ];
    let mut hidden = sequence.to_vec();
    hidden.extend(
        table_shape
            .iter()
            .skip(1)
            .map(|size| dimension::Value::DimValue(*size)),
    );
    let gather = NodeProto {
        input: vec!["table".to_owned(), "input_ids".to_owned()],
        output: vec!["hidden".to_owned()],
        name: "gather".to_owned(),
        op_type: op_type.to_owned(),
        attribute: vec![AttributeProto {
            name: "axis".to_owned(),
            r#type: attribute_proto::AttributeType::Int as i32,
            i: 0,
            ..AttributeProto::default()
        }],
        ..NodeProto::default()
    };

    model_of(GraphProto {
        node: vec![gather],
        name: "fixture".to_owned(),
        initializer: vec![TensorProto {
            dims: table_shape.to_vec(),
            data_type: DataType::Float as i32,
            float_data: table.to_vec(),
            name: "table".to_owned(),
            ..TensorProto::default()
        }],
        input: inputs
            .iter()
            .map(|name| value_info(name, DataType::Int64, &sequence))
            .collect(),
        output: vec![value_info("hidden", DataType::Float, &hidden)],
        ..GraphProto::default()
    })
}

/// Returns a gathering model over `table`.
pub(crate) fn onnx_model(inputs: &[&str], table_shape: &[i64], table: &[f32]) -> Vec<u8> {
    onnx_model_with("Gather", inputs, table_shape, table)
}

/// Returns the fixture's table of `width` numbers per token: [`ROWS`], then
/// zeros.
pub(crate) fn table(width: usize) -> Vec<f32> {
    ROWS.iter()
        .flat_map(|row| {
            let mut padded = row.to_vec();
            padded.resize(width, 0.0);

            padded
        })
        .collect()
}

/// Returns the fixture's ONNX model of vectors of `width` numbers, at least
/// four.
pub(crate) fn model_onnx(width: usize) -> Vec<u8> {
    let columns = i64::try_from(width).unwrap_or(i64::MAX);

    onnx_model(&INPUTS, &[7, columns], &table(width))
}

/// Returns the hexadecimal SHA-256 of `bytes`.
pub(crate) fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Writes `tokenizer` and `model` into `directory` where the provider looks
/// for them and returns the files with their checksums.
///
/// # Errors
/// Returns the write's failure.
pub(crate) fn write(
    directory: &Path,
    tokenizer: &[u8],
    model: &[u8],
) -> std::io::Result<LocalOnnxFiles> {
    std::fs::create_dir_all(directory.join("onnx"))?;
    std::fs::write(directory.join("tokenizer.json"), tokenizer)?;
    std::fs::write(directory.join("onnx/model_int8.onnx"), model)?;

    Ok(LocalOnnxFiles::new(
        directory,
        sha256(model),
        sha256(tokenizer),
    ))
}

/// Writes the fixture with vectors of `width` numbers into `directory`.
///
/// # Errors
/// Returns the write's failure.
pub(crate) fn write_fixture(directory: &Path, width: usize) -> std::io::Result<LocalOnnxFiles> {
    write(directory, &tokenizer_json(), &model_onnx(width))
}
