// SPDX-License-Identifier: GPL-2.0-only

use crate::bytes::hex_encode;
use crate::sha::sha256;
use crate::{Error, Result};

pub const CI_MARKER_MAGIC: &str = "spellx-bootimg-ci-marker 1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiMarker {
    pub status: String,
    pub image_sha256: String,
    pub commit: String,
    pub run_id: String,
}

pub fn render_ci_marker(image: &[u8], commit: &str, run_id: &str) -> Result<String> {
    validate_commit(commit)?;
    validate_run_id(run_id)?;
    let digest = hex_encode(&sha256(image));
    Ok(format!(
        "{CI_MARKER_MAGIC}\nstatus=passed\nimage_sha256={digest}\ncommit={commit}\nrun_id={run_id}\n"
    ))
}

pub fn verify_ci_marker(image: &[u8], text: &str) -> Result<CiMarker> {
    let mut lines = text.lines();
    let header = lines
        .next()
        .ok_or_else(|| Error::new("refusing image: CI marker is empty"))?;
    if header != CI_MARKER_MAGIC {
        return Err(Error::new(format!(
            "refusing image: unsupported CI marker header `{header}`, expected `{CI_MARKER_MAGIC}`"
        )));
    }

    let mut status = None;
    let mut image_sha256 = None;
    let mut commit = None;
    let mut run_id = None;
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let (key, value) = line.split_once('=').ok_or_else(|| {
            Error::new(format!("refusing image: malformed CI marker line `{line}`"))
        })?;
        match key {
            "status" => set_once(&mut status, key, value)?,
            "image_sha256" => set_once(&mut image_sha256, key, value)?,
            "commit" => set_once(&mut commit, key, value)?,
            "run_id" => set_once(&mut run_id, key, value)?,
            _ => {
                return Err(Error::new(format!(
                    "refusing image: unknown CI marker field `{key}`"
                )));
            }
        }
    }

    let status =
        status.ok_or_else(|| Error::new("refusing image: CI marker is missing `status`"))?;
    if status != "passed" {
        return Err(Error::new(format!(
            "refusing image: CI marker status is `{status}`, not `passed`"
        )));
    }
    let image_sha256 = image_sha256
        .ok_or_else(|| Error::new("refusing image: CI marker is missing `image_sha256`"))?;
    if image_sha256.len() != 64 || !image_sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(Error::new(format!(
            "refusing image: CI marker image_sha256 `{image_sha256}` is not a SHA-256 digest"
        )));
    }
    let commit =
        commit.ok_or_else(|| Error::new("refusing image: CI marker is missing `commit`"))?;
    validate_commit(&commit)?;
    let run_id =
        run_id.ok_or_else(|| Error::new("refusing image: CI marker is missing `run_id`"))?;
    validate_run_id(&run_id)?;

    let actual = hex_encode(&sha256(image));
    if !actual.eq_ignore_ascii_case(&image_sha256) {
        return Err(Error::new(format!(
            "refusing image: CI marker sha256 {image_sha256} does not match image {actual}"
        )));
    }

    Ok(CiMarker {
        status,
        image_sha256,
        commit,
        run_id,
    })
}

fn set_once(slot: &mut Option<String>, key: &str, value: &str) -> Result<()> {
    if value.is_empty() {
        return Err(Error::new(format!(
            "refusing image: CI marker field `{key}` is empty"
        )));
    }
    if slot.is_some() {
        return Err(Error::new(format!(
            "refusing image: duplicate CI marker field `{key}`"
        )));
    }
    *slot = Some(value.to_string());
    Ok(())
}

fn validate_commit(commit: &str) -> Result<()> {
    if commit.len() < 7 || commit.len() > 64 || !commit.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(Error::new(format!(
            "CI commit must be 7 to 64 hex characters, got `{commit}`"
        )));
    }
    Ok(())
}

fn validate_run_id(run_id: &str) -> Result<()> {
    if run_id.is_empty() || run_id.bytes().any(|byte| byte.is_ascii_whitespace()) {
        return Err(Error::new(format!(
            "CI run id must be nonempty without whitespace, got `{run_id}`"
        )));
    }
    Ok(())
}
