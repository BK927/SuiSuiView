//! AI image-generation metadata that common tools embed in their output: the
//! Stable Diffusion web UI `parameters` text (a PNG text chunk, or EXIF
//! UserComment in JPEG/WebP), ComfyUI's `prompt`/`workflow` PNG chunks and
//! NovelAI's `Description`/`Comment` chunks. It is only read for the
//! current-page info panel and never leaves the machine.

use serde_json::Value;
use std::io::Cursor;

/// Upper bound for one decompressed PNG text chunk.
const TEXT_DECOMPRESSION_LIMIT: usize = 4 * 1024 * 1024;
/// Longest text shown for a single field; workflows can be far larger.
const DISPLAY_LIMIT_CHARS: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenerationTool {
    StableDiffusionWebUi,
    ComfyUi,
    NovelAi,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenerationInfo {
    pub tool: GenerationTool,
    pub prompt: Option<String>,
    pub negative_prompt: Option<String>,
    pub settings: Option<String>,
    /// Size of an embedded ComfyUI workflow graph, which is not shown as text.
    pub workflow_bytes: Option<usize>,
}

/// Reads the PNG text chunks written before the image data.
pub fn read_png_generation_info(bytes: &[u8]) -> Option<GenerationInfo> {
    from_text_chunks(&png_text_chunks(bytes))
}

/// Reads an EXIF UserComment value; only web UI parameters are recognised,
/// so ordinary camera or editor comments are ignored.
pub fn generation_info_from_user_comment(raw: &[u8]) -> Option<GenerationInfo> {
    let text = decode_user_comment(raw)?;
    looks_like_webui_parameters(&text).then(|| parse_webui_parameters(&text))
}

fn png_text_chunks(bytes: &[u8]) -> Vec<(String, String)> {
    let Ok(reader) = png::Decoder::new(Cursor::new(bytes)).read_info() else {
        return Vec::new();
    };
    let info = reader.info();
    let mut chunks: Vec<(String, String)> = info
        .uncompressed_latin1_text
        .iter()
        .map(|chunk| (chunk.keyword.clone(), chunk.text.clone()))
        .collect();
    for chunk in &info.compressed_latin1_text {
        let mut chunk = chunk.clone();
        if chunk
            .decompress_text_with_limit(TEXT_DECOMPRESSION_LIMIT)
            .is_ok()
        {
            if let Ok(text) = chunk.get_text() {
                chunks.push((chunk.keyword, text));
            }
        }
    }
    for chunk in &info.utf8_text {
        let mut chunk = chunk.clone();
        if chunk
            .decompress_text_with_limit(TEXT_DECOMPRESSION_LIMIT)
            .is_ok()
        {
            if let Ok(text) = chunk.get_text() {
                chunks.push((chunk.keyword, text));
            }
        }
    }
    chunks
}

fn from_text_chunks(chunks: &[(String, String)]) -> Option<GenerationInfo> {
    let get = |key: &str| {
        chunks
            .iter()
            .find(|(keyword, _)| keyword == key)
            .map(|(_, text)| text.as_str())
    };
    if let Some(parameters) = get("parameters") {
        return Some(parse_webui_parameters(parameters));
    }
    let workflow = get("workflow");
    let comfy_prompts = get("prompt").and_then(comfy_prompt_texts);
    if workflow.is_some() || comfy_prompts.is_some() {
        return Some(GenerationInfo {
            tool: GenerationTool::ComfyUi,
            prompt: comfy_prompts.map(|text| limit_display(&text)),
            negative_prompt: None,
            settings: None,
            workflow_bytes: workflow.map(str::len),
        });
    }
    let software_is_novelai =
        get("Software").is_some_and(|software| software.starts_with("NovelAI"));
    let comment = get("Comment").and_then(|comment| serde_json::from_str::<Value>(comment).ok());
    if software_is_novelai || (get("Description").is_some() && comment.is_some()) {
        return Some(parse_novelai(get("Description"), comment.as_ref()));
    }
    None
}

/// Splits the web UI's `parameters` text: prompt lines, then an optional
/// `Negative prompt:` block, then the `Steps: ...` settings line(s).
fn parse_webui_parameters(text: &str) -> GenerationInfo {
    let lines: Vec<&str> = text.lines().collect();
    let settings_start = lines
        .iter()
        .rposition(|line| line.trim_start().starts_with("Steps: "));
    let (body, settings) = match settings_start {
        Some(index) => (&lines[..index], Some(lines[index..].join("\n"))),
        None => (&lines[..], None),
    };
    let negative_start = body
        .iter()
        .position(|line| line.trim_start().starts_with("Negative prompt:"));
    let (prompt_lines, negative) = match negative_start {
        Some(index) => {
            let first = body[index]
                .trim_start()
                .trim_start_matches("Negative prompt:")
                .trim_start();
            let mut negative = vec![first];
            negative.extend_from_slice(&body[index + 1..]);
            (&body[..index], Some(negative.join("\n")))
        }
        None => (body, None),
    };
    GenerationInfo {
        tool: GenerationTool::StableDiffusionWebUi,
        prompt: non_empty(&prompt_lines.join("\n")),
        negative_prompt: negative.as_deref().and_then(non_empty),
        settings: settings.as_deref().and_then(non_empty),
        workflow_bytes: None,
    }
}

fn looks_like_webui_parameters(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim_start();
        line.starts_with("Steps: ") || line.starts_with("Negative prompt:")
    })
}

/// ComfyUI stores its API graph as `{"<node id>": {"class_type", "inputs"}}`.
/// The text of every text-encode node is returned in node order; which one is
/// positive or negative depends on the graph, so they are not labelled.
fn comfy_prompt_texts(json: &str) -> Option<String> {
    let graph = serde_json::from_str::<Value>(json).ok()?;
    let nodes = graph.as_object()?;
    let mut texts: Vec<(u64, String, &str)> = nodes
        .iter()
        .filter_map(|(id, node)| {
            let class_type = node.get("class_type")?.as_str()?;
            if !class_type.contains("TextEncode") {
                return None;
            }
            let text = node.get("inputs")?.get("text")?.as_str()?.trim();
            (!text.is_empty()).then(|| (id.parse().unwrap_or(u64::MAX), id.clone(), text))
        })
        .collect();
    texts.sort_by(|left, right| (left.0, &left.1).cmp(&(right.0, &right.1)));
    let joined = texts
        .into_iter()
        .map(|(_, _, text)| text)
        .collect::<Vec<_>>()
        .join("\n\n");
    non_empty(&joined)
}

fn parse_novelai(description: Option<&str>, comment: Option<&Value>) -> GenerationInfo {
    let field = |key: &str| comment.and_then(|comment| comment.get(key));
    let settings = [
        ("Steps", "steps"),
        ("Scale", "scale"),
        ("Sampler", "sampler"),
        ("Seed", "seed"),
        ("Strength", "strength"),
        ("Noise", "noise"),
    ]
    .into_iter()
    .filter_map(|(label, key)| {
        let value = field(key)?;
        let value = value
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| value.to_string());
        Some(format!("{label}: {value}"))
    })
    .collect::<Vec<_>>()
    .join(", ");
    GenerationInfo {
        tool: GenerationTool::NovelAi,
        prompt: description.and_then(non_empty),
        negative_prompt: field("uc").and_then(Value::as_str).and_then(non_empty),
        settings: non_empty(&settings),
        workflow_bytes: None,
    }
}

/// EXIF UserComment: an 8-byte character-code header, then the text. The web
/// UI writes `UNICODE` as UTF-16 (big-endian through piexif); little-endian
/// writers exist, so the byte order is inferred from the first code unit.
fn decode_user_comment(raw: &[u8]) -> Option<String> {
    let (header, body) = (raw.get(..8)?, &raw[8..]);
    let text = if header == b"UNICODE\0" {
        let big_endian = !matches!(body, [first, 0, ..] if *first != 0);
        let units: Vec<u16> = body
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| {
                if big_endian {
                    u16::from_be_bytes(pair)
                } else {
                    u16::from_le_bytes(pair)
                }
            })
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(body).into_owned()
    };
    non_empty(text.trim_end_matches('\0'))
}

fn non_empty(text: &str) -> Option<String> {
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| limit_display(trimmed))
}

fn limit_display(text: &str) -> String {
    match text.char_indices().nth(DISPLAY_LIMIT_CHARS) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WEBUI: &str = "masterpiece, 1girl, reading a comic\nsoft light\nNegative prompt: lowres, blurry\nextra fingers\nSteps: 28, Sampler: DPM++ 2M, CFG scale: 7, Seed: 1234, Size: 832x1216, Model: example";

    fn png_with_text(chunks: &[(&str, &str, u8)]) -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            for (keyword, text, kind) in chunks {
                match kind {
                    0 => encoder.add_text_chunk((*keyword).into(), (*text).into()),
                    1 => encoder.add_ztxt_chunk((*keyword).into(), (*text).into()),
                    _ => encoder.add_itxt_chunk((*keyword).into(), (*text).into()),
                }
                .unwrap();
            }
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&[0, 0, 0, 255]).unwrap();
        }
        bytes
    }

    #[test]
    fn webui_parameters_split_into_prompt_negative_and_settings() {
        let info = parse_webui_parameters(WEBUI);
        assert_eq!(info.tool, GenerationTool::StableDiffusionWebUi);
        assert_eq!(
            info.prompt.as_deref(),
            Some("masterpiece, 1girl, reading a comic\nsoft light")
        );
        assert_eq!(
            info.negative_prompt.as_deref(),
            Some("lowres, blurry\nextra fingers")
        );
        assert!(info.settings.as_deref().unwrap().starts_with("Steps: 28,"));
    }

    #[test]
    fn webui_parameters_without_negative_or_settings_keep_the_prompt() {
        let info = parse_webui_parameters("just a prompt");
        assert_eq!(info.prompt.as_deref(), Some("just a prompt"));
        assert_eq!(info.negative_prompt, None);
        assert_eq!(info.settings, None);
    }

    #[test]
    fn png_parameters_are_read_from_text_ztxt_and_itxt_chunks() {
        for kind in [0u8, 1, 2] {
            let bytes = png_with_text(&[("parameters", WEBUI, kind)]);
            let info = read_png_generation_info(&bytes).expect("parameters chunk");
            assert_eq!(
                info.tool,
                GenerationTool::StableDiffusionWebUi,
                "kind {kind}"
            );
            assert!(info.settings.is_some(), "kind {kind}");
        }
    }

    #[test]
    fn png_without_generation_chunks_has_no_info() {
        let bytes = png_with_text(&[("Title", "A page", 0), ("Software", "GIMP", 0)]);
        assert_eq!(read_png_generation_info(&bytes), None);
        assert_eq!(read_png_generation_info(b"not a png"), None);
    }

    #[test]
    fn comfy_prompt_lists_text_encode_nodes_in_node_order() {
        let prompt = r#"{
            "6": {"class_type": "CLIPTextEncode", "inputs": {"text": "a cat reading", "clip": ["4", 1]}},
            "3": {"class_type": "KSampler", "inputs": {"seed": 5}},
            "7": {"class_type": "CLIPTextEncode", "inputs": {"text": "blurry", "clip": ["4", 1]}},
            "12": {"class_type": "CLIPTextEncodeSDXL", "inputs": {"text": ["10", 0]}}
        }"#;
        let bytes = png_with_text(&[("prompt", prompt, 0), ("workflow", "{\"nodes\": []}", 0)]);
        let info = read_png_generation_info(&bytes).unwrap();
        assert_eq!(info.tool, GenerationTool::ComfyUi);
        assert_eq!(info.prompt.as_deref(), Some("a cat reading\n\nblurry"));
        assert_eq!(info.workflow_bytes, Some("{\"nodes\": []}".len()));
    }

    #[test]
    fn novelai_description_and_comment_fill_the_fields() {
        let comment =
            r#"{"steps": 28, "scale": 5.0, "sampler": "k_euler", "seed": 42, "uc": "lowres"}"#;
        let bytes = png_with_text(&[
            ("Software", "NovelAI", 0),
            ("Description", "a girl on a bench", 0),
            ("Comment", comment, 0),
        ]);
        let info = read_png_generation_info(&bytes).unwrap();
        assert_eq!(info.tool, GenerationTool::NovelAi);
        assert_eq!(info.prompt.as_deref(), Some("a girl on a bench"));
        assert_eq!(info.negative_prompt.as_deref(), Some("lowres"));
        assert_eq!(
            info.settings.as_deref(),
            Some("Steps: 28, Scale: 5.0, Sampler: k_euler, Seed: 42")
        );
    }

    #[test]
    fn user_comment_decodes_both_utf16_byte_orders_and_ascii() {
        let text = "a prompt\nSteps: 20, Seed: 1";
        let mut be = b"UNICODE\0".to_vec();
        be.extend(text.encode_utf16().flat_map(u16::to_be_bytes));
        let mut le = b"UNICODE\0".to_vec();
        le.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        let mut ascii = b"ASCII\0\0\0".to_vec();
        ascii.extend_from_slice(text.as_bytes());
        for raw in [be, le, ascii] {
            let info = generation_info_from_user_comment(&raw).expect("web UI parameters");
            assert_eq!(info.prompt.as_deref(), Some("a prompt"));
            assert_eq!(info.settings.as_deref(), Some("Steps: 20, Seed: 1"));
        }
    }

    #[test]
    fn ordinary_user_comments_are_not_generation_info() {
        let mut raw = b"ASCII\0\0\0".to_vec();
        raw.extend_from_slice(b"Shot on a rainy day");
        assert_eq!(generation_info_from_user_comment(&raw), None);
        assert_eq!(generation_info_from_user_comment(b"short"), None);
    }

    #[test]
    fn long_fields_are_cut_for_display() {
        let long = "x".repeat(DISPLAY_LIMIT_CHARS + 10);
        let info = parse_webui_parameters(&long);
        let prompt = info.prompt.unwrap();
        assert_eq!(prompt.chars().count(), DISPLAY_LIMIT_CHARS + 1);
        assert!(prompt.ends_with('…'));
    }
}
