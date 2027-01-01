use {
    crate::{DiscoveredModel, ModelCapabilities},
    serde::Deserialize,
    std::collections::HashSet,
};
#[derive(Debug, Deserialize)]
struct NearAiModelList {
    #[serde(default)]
    models: Vec<NearAiModel>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct NearAiModel {
    model_id: String,
    #[serde(default)]
    metadata: NearAiModelMetadata,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct NearAiModelMetadata {
    #[serde(default)]
    verifiable: bool,
    #[serde(default)]
    model_display_name: Option<String>,
    #[serde(default)]
    attestation_supported: bool,
    #[serde(default)]
    architecture: Option<NearAiArchitecture>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct NearAiArchitecture {
    #[serde(default)]
    input_modalities: Vec<String>,
    #[serde(default)]
    output_modalities: Vec<String>,
}

fn has_modality(modalities: &[String], expected: &str) -> bool {
    modalities
        .iter()
        .any(|value| value.eq_ignore_ascii_case(expected))
}

fn is_tee_model(metadata: &NearAiModelMetadata) -> bool {
    metadata.verifiable || metadata.attestation_supported
}

fn is_known_non_chat_model(model_id: &str) -> bool {
    let lower_id = model_id.to_ascii_lowercase();
    lower_id == "openai/privacy-filter" || lower_id.contains("reranker")
}

fn catalog_capabilities_for(model_id: &str, metadata: &NearAiModelMetadata) -> ModelCapabilities {
    let mut capabilities = ModelCapabilities::infer(model_id);
    capabilities.tools = false;
    capabilities.reasoning = false;

    if !capabilities.text_generation {
        return ModelCapabilities {
            text_generation: false,
            vision: false,
            ..capabilities
        };
    }

    let Some(architecture) = metadata.architecture.as_ref() else {
        return capabilities;
    };

    capabilities.vision = has_modality(&architecture.input_modalities, "image");
    if architecture.input_modalities.is_empty() && architecture.output_modalities.is_empty() {
        capabilities.text_generation = false;
        return capabilities;
    }
    capabilities.text_generation = !has_modality(&architecture.input_modalities, "audio")
        && (architecture.output_modalities.is_empty()
            || has_modality(&architecture.output_modalities, "text"));

    capabilities
}

fn is_text_generation_model(model_id: &str, metadata: &NearAiModelMetadata) -> bool {
    !is_known_non_chat_model(model_id)
        && catalog_capabilities_for(model_id, metadata).text_generation
}

fn display_name_for(model: &NearAiModel) -> String {
    model
        .metadata
        .model_display_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(&model.model_id)
        .to_string()
}

pub(super) fn parse_models_payload(
    payload: serde_json::Value,
) -> Result<Vec<DiscoveredModel>, serde_json::Error> {
    let parsed: NearAiModelList = serde_json::from_value(payload)?;
    let mut seen = HashSet::new();
    let mut models: Vec<DiscoveredModel> = parsed
        .models
        .into_iter()
        .filter(|model| is_text_generation_model(&model.model_id, &model.metadata))
        .filter(|model| seen.insert(model.model_id.clone()))
        .map(|model| {
            let recommended = is_tee_model(&model.metadata);
            DiscoveredModel::new(model.model_id.clone(), display_name_for(&model))
                .with_recommended(recommended)
                .with_capabilities(catalog_capabilities_for(&model.model_id, &model.metadata))
        })
        .collect();

    models.sort_by(|a, b| {
        b.recommended
            .cmp(&a.recommended)
            .then_with(|| a.display_name.cmp(&b.display_name))
    });

    Ok(models)
}
