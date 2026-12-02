//! `adb` commands (M12, spec section 13.4): the attached devices, and a read-only dump of one
//! device's log buffers captured like `logscope run`. The device is named with `--serial`
//! unless only one is attached; its properties and whether it accepts `logcat -b all` are
//! detected first and recorded as the capture's conditions. Buffers are never cleared and no
//! other device command is run.

use std::ffi::OsString;
use std::path::PathBuf;

use clap::{Args, Subcommand};
use logscope_core::formats::FormatRegistry;
use logscope_core::render::{Limits, Page, Redactions, json_page, text_page};
use logscope_model::{CancelToken, Result};
use logscope_process::adb;
use serde_json::{Map, Value, json};

use crate::analysis::OUTPUT_SCHEMA_VERSION;
use crate::run::{RunArgs, run_command};

#[derive(Debug, Args)]
pub struct AdbArgs {
    #[command(subcommand)]
    pub action: AdbAction,
}

#[derive(Debug, Subcommand)]
pub enum AdbAction {
    /// Attached devices and their state (`adb devices -l`).
    Devices {
        /// The adb program (default: `adb` from PATH).
        #[arg(long)]
        adb: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Captures a dump of a device's log buffers (`logcat -d -v threadtime -b all`), with its
    /// properties as conditions; prints a bounded preview and exits like `logscope run`.
    Dump(Box<DumpArgs>),
}

impl AdbAction {
    pub fn json(&self) -> bool {
        match self {
            AdbAction::Devices { json, .. } => *json,
            AdbAction::Dump(d) => d.json,
        }
    }
}

#[derive(Debug, Args)]
pub struct DumpArgs {
    /// Serial of the device (`adb devices`); needed when several are attached.
    #[arg(long, short = 's')]
    pub serial: Option<String>,
    /// The adb program (default: `adb` from PATH).
    #[arg(long)]
    pub adb: Option<PathBuf>,
    /// Attach the capture to this investigation.
    #[arg(long)]
    pub investigation: Option<String>,
    /// Stop the dump after this duration (`30s`, `10m`).
    #[arg(long)]
    pub timeout: Option<String>,
    /// More run conditions (`build=1.3.0`; repeatable), after the device's.
    #[arg(long = "condition", value_name = "KEY=VALUE")]
    pub conditions: Vec<String>,
    #[arg(long)]
    pub json: bool,
    /// Output target of the preview in estimated tokens.
    #[arg(long)]
    pub max_tokens: Option<u64>,
}

fn program(adb: &Option<PathBuf>) -> OsString {
    adb.as_ref()
        .map_or_else(|| OsString::from("adb"), |p| p.clone().into_os_string())
}

pub fn run_devices(adb_path: &Option<PathBuf>, json_output: bool) -> Result<Page> {
    let devices = adb::devices(&program(adb_path))?;
    let mut redactions = Redactions::default();
    let mut clean = |v: &Option<String>| v.as_deref().map(|s| redactions.clean(s));
    let items: Vec<Value> = devices
        .iter()
        .map(|d| {
            json!({
                "serial": d.serial,
                "state": d.state,
                "model": clean(&d.model),
                "product": clean(&d.product),
                "transport_id": d.transport_id,
            })
        })
        .collect();
    let limits = Limits::resolve(None, None);
    if json_output {
        let mut e = Map::new();
        e.insert("schema_version".into(), json!(OUTPUT_SCHEMA_VERSION));
        e.insert("kind".into(), json!("adb_devices"));
        e.insert("redactions".into(), json!(redactions.0));
        return Ok(json_page(e, items, &limits));
    }
    let header = vec![format!("{} device(s) attached", items.len())];
    let rows: Vec<String> = items
        .iter()
        .map(|d| {
            let mut row = format!(
                "{:<22} {}",
                d["serial"].as_str().unwrap_or(""),
                d["state"].as_str().unwrap_or("")
            );
            if let Some(model) = d["model"].as_str() {
                row.push_str(&format!("  model {model}"));
            }
            row
        })
        .collect();
    Ok(text_page(&header, &rows, &[], &limits))
}

/// Selects the device, detects its capabilities and runs the dump through the capture of
/// `logscope run`. Returns the text to print and the exit code.
pub fn run_dump(
    args: &DumpArgs,
    formats: &FormatRegistry,
    cancel: &CancelToken,
) -> Result<(String, i32)> {
    let adb_program = program(&args.adb);
    let devices = adb::devices(&adb_program)?;
    let device = adb::select(&devices, args.serial.as_deref())?;
    let caps = adb::capabilities(&adb_program, &device.serial)?;
    let mut conditions: Vec<String> = caps
        .properties
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect();
    conditions.push(format!(
        "buffers={}",
        if caps.all_buffers { "all" } else { "default" }
    ));
    conditions.extend(args.conditions.iter().cloned());
    let mut command = vec![adb_program];
    command.extend(adb::logcat_dump_args(&device.serial, caps.all_buffers));
    let run = RunArgs {
        investigation: args.investigation.clone(),
        format: Some("logcat".into()),
        timeout: args.timeout.clone(),
        json: args.json,
        max_tokens: args.max_tokens,
        conditions,
        command,
    };
    Ok(run_command(&run, formats, cancel))
}
