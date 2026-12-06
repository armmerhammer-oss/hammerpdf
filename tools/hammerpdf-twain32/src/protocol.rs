use serde::{Deserialize, Serialize};

fn default_true() -> bool {
    true
}

/// Color mode requested over the JSON-lines protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HelperColorMode {
    Color,
    Gray,
    Bw,
}

/// Paper frame size requested over the JSON-lines protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HelperPaperSize {
    A4,
    Letter,
    Legal,
    Auto,
}

/// Paper feed path requested over the JSON-lines protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HelperScanSource {
    Flatbed,
    Adf,
    Duplex,
}

/// Input command sent from the parent x64 process on stdin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum HelperCommand {
    ListSources,
    Scan {
        source_name: String,
        dpi: u32,
        color: HelperColorMode,
        paper: HelperPaperSize,
        source: HelperScanSource,
        show_vendor_ui: bool,
        out_dir: String,
    },
    Cancel,
}

/// Discovered TWAIN data source entry returned inside [`HelperEvent::Sources`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelperDevice {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub manufacturer: String,
    #[serde(default)]
    pub product_family: String,
    #[serde(default)]
    pub supports_adf: bool,
    #[serde(default = "default_true")]
    pub supports_vendor_ui: bool,
}

/// Streaming event emitted on stdout by `hammerpdf-twain32.exe`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum HelperEvent {
    Sources { devices: Vec<HelperDevice> },
    Progress { message: String },
    Page { path: String, width: u32, height: u32, dpi: f64 },
    Done { pages: usize },
    Cancelled,
    Error { message: String },
}

#[cfg(test)]
mod tests {
    use super::{HelperColorMode, HelperCommand, HelperDevice, HelperEvent, HelperPaperSize, HelperScanSource};

    #[test]
    fn test_protocol_roundtrip_commands_and_events() {
        let cmd: HelperCommand = serde_json::from_str(
            r#"{"cmd":"scan","source_name":"Canon G2010 series","dpi":300,"color":"color","paper":"a4","source":"flatbed","show_vendor_ui":false,"out_dir":"C:\\Temp\\scan"}"#,
        )
        .expect("parse scan command");
        assert_eq!(
            cmd,
            HelperCommand::Scan {
                source_name: "Canon G2010 series".into(),
                dpi: 300,
                color: HelperColorMode::Color,
                paper: HelperPaperSize::A4,
                source: HelperScanSource::Flatbed,
                show_vendor_ui: false,
                out_dir: "C:\\Temp\\scan".into(),
            }
        );

        let list_cmd: HelperCommand = serde_json::from_str(r#"{"cmd":"list_sources"}"#).expect("parse list_sources");
        assert_eq!(list_cmd, HelperCommand::ListSources);

        let ev = HelperEvent::Sources {
            devices: vec![HelperDevice {
                id: "Canon G2010 series".into(),
                name: "Canon G2010 series".into(),
                manufacturer: "Canon".into(),
                product_family: "SG20".into(),
                supports_adf: false,
                supports_vendor_ui: true,
            }],
        };
        let encoded = serde_json::to_string(&ev).expect("serialize sources");
        let decoded: HelperEvent = serde_json::from_str(&encoded).expect("deserialize sources");
        assert_eq!(decoded, ev);
    }
}
