//! Emit the desktop wire schema for a card in snapshot, questions and answer_question.
use qiao_protocol::questions::TaskQuestionCard;
use schemars::generate::SchemaSettings;

fn main() -> serde_json::Result<()> {
    let schema = SchemaSettings::draft2020_12()
        .for_serialize()
        .into_generator()
        .into_root_schema_for::<TaskQuestionCard>();
    println!("{}", serde_json::to_string_pretty(&schema)?);
    Ok(())
}
