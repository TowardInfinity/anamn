//! Optional HTTP embeddings client for `context --semantic` (issue #60).
//!
//! No SDK: an OpenAI-compatible `/embeddings` request is POSTed with `ureq`
//! and the vectors are read back. Core stays network-free — this is the CLI
//! side of the [`Embedder`] seam.

use anamn_core::recommend::Embedder;

/// Posts `{"model"?, "input": [texts]}` and reads `{"data": [{"embedding": [...]}]}`.
pub struct HttpEmbedder {
    pub url: String,
    pub model: Option<String>,
    /// Bearer token (from `ANAMN_SEMANTIC_API_KEY`); never read from config.
    pub api_key: Option<String>,
}

impl Embedder for HttpEmbedder {
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, String> {
        let body = match self.model.as_deref().filter(|m| !m.trim().is_empty()) {
            Some(m) => serde_json::json!({"model": m, "input": texts}),
            None => serde_json::json!({"input": texts}),
        };
        let value =
            crate::extract::post_json_as(&self.url, self.api_key.as_deref(), body, "semantic")
                .map_err(|e| e.to_string())?;
        let data = value["data"]
            .as_array()
            .ok_or_else(|| "semantic: missing data[]".to_string())?;
        let mut out = Vec::with_capacity(data.len());
        for row in data {
            let dims = row["embedding"]
                .as_array()
                .ok_or_else(|| "semantic: missing embedding[]".to_string())?;
            let v: Vec<f32> = dims
                .iter()
                .map(|x| x.as_f64().unwrap_or(0.0) as f32)
                .collect();
            if v.is_empty() {
                return Err("semantic: empty embedding".to_string());
            }
            out.push(v);
        }
        Ok(out)
    }
}
