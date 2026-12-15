//! Block proofs: tie single 16 KiB blocks to the v2 piece hashes in the .torrent (BEP 52 hash trees).
//! The site names random blocks; the answer is each block's sibling hashes from leaf to piece hash,
//! uploaded in parts. The site folds them up against Hugging Face's bytes, so a torrent whose bytes differ
//! is caught a block at a time. Optional on the site: a failure is reported in the payload, never fatal.
//! PF_NO_BLOCK_PROOFS=1 turns them off.

use std::io::{Read, Seek, SeekFrom};

use serde_json::{Value, json};

use crate::api::SiteClient;
use crate::error::{Error, Result};
use crate::torrent::hybrid::Blocks;
use crate::torrent::hybrid::MAX_PIECE_LENGTH;
use crate::torrent::hybrid::merkle::{BLOCK, Hash, ZERO};
use crate::util::text::printable;

/// Sibling hashes per upload: the most the site takes in one part.
pub const PART_BYTES: usize = 1 << 20;

fn levels(mut layer: Vec<Hash>, width: usize) -> Vec<Vec<Hash>> {
    use sha2::{Digest, Sha256};
    layer.resize(width, ZERO);
    let mut all = vec![layer];
    while all.last().is_some_and(|l| l.len() > 1) {
        let up = all[all.len() - 1]
            .chunks(2)
            .map(|c| {
                let mut h = Sha256::new();
                h.update(c[0]);
                h.update(c[1]);
                h.finalize().into()
            })
            .collect();
        all.push(up);
    }
    all
}

fn read_hashes(blocks: &mut Blocks, first: u64, count: usize) -> Result<Vec<Hash>> {
    let off = first
        .checked_mul(32)
        .ok_or_else(|| Error::Unreadable("block offset overflow".into()))?;
    let len = count
        .checked_mul(32)
        .ok_or_else(|| Error::Unreadable("block count overflow".into()))?;
    blocks.file.seek(SeekFrom::Start(off))?;
    let mut data = vec![0u8; len];
    blocks.file.read_exact(&mut data)?;
    Ok(data
        .chunks(32)
        .map(|c| c.try_into().unwrap_or(ZERO))
        .collect())
}

/// The sibling hashes of each (path, block) pick, concatenated. The tree is the block's piece for a file
/// longer than one piece, else the whole file. Picks of one piece share one tree.
pub fn siblings(blocks: &mut Blocks, picks: &[(String, u64)], plen: u64) -> Result<Vec<u8>> {
    if !plen.is_power_of_two() || !(BLOCK as u64..=MAX_PIECE_LENGTH).contains(&plen) {
        return Err(Error::Unreadable(format!("invalid pieceLength {plen}")));
    }
    if picks.len() > 100_000 {
        return Err(Error::Unreadable("too many block proof picks".into()));
    }
    let per_piece = plen / BLOCK as u64;
    let mut out = Vec::new();
    // The tree the last pick was in, (path, first block), and its levels from the leaves up.
    let mut tree: Option<(String, u64)> = None;
    let mut lv: Vec<Vec<Hash>> = Vec::new();
    for (path, block) in picks {
        let &(_, first, count) =
            blocks
                .files
                .iter()
                .find(|(p, _, _)| p == path)
                .ok_or_else(|| {
                    Error::Invalid(format!(
                        "the site asked for {path}, which is not in the torrent"
                    ))
                })?;
        if *block >= count {
            return Err(Error::Invalid(format!(
                "the site asked for block {block} of {path}, which has {count}"
            )));
        }
        let (base, width) = if count > per_piece {
            (block - block % per_piece, per_piece)
        } else {
            let w = count
                .checked_next_power_of_two()
                .ok_or_else(|| Error::Unreadable("block count too large".into()))?;
            (0, w)
        };
        if tree.as_ref() != Some(&(path.clone(), base)) {
            let start = first
                .checked_add(base)
                .ok_or_else(|| Error::Unreadable("block index overflow".into()))?;
            let layer = read_hashes(blocks, start, width.min(count - base) as usize)?;
            lv = levels(layer, width as usize);
            tree = Some((path.clone(), base));
        }
        let mut index = (block - base) as usize;
        for level in &lv[..lv.len() - 1] {
            out.extend_from_slice(&level[index ^ 1]);
            index /= 2;
        }
    }
    Ok(out)
}

pub fn enabled() -> bool {
    enabled_in(&crate::config::process_env)
}

fn enabled_in(env: crate::config::Env) -> bool {
    !crate::config::flag_in(env, "PF_NO_BLOCK_PROOFS")
}

/// Ask which blocks to prove, upload the answer in parts, and return the fields to add to the
/// submission: {} (no proofs), {"blockProofParts": n}, or {"blockProofsError": reason}.
pub async fn answer(
    site: &SiteClient,
    key: &str,
    torrent: &[u8],
    blocks: Option<&mut Blocks>,
) -> Value {
    let Some(blocks) = blocks else {
        return json!({});
    };
    let run = async {
        let body = json!({"torrent": data_encoding::BASE64.encode(torrent)});
        let (status, ch) = site
            .post_json(key, "/api/block-challenge", &body, 120)
            .await?;
        if status != 200 {
            return Err(Error::Other(format!(
                "HTTP {status}: {}",
                ch["error"].as_str().unwrap_or("no challenge")
            )));
        }
        let picks: Vec<(String, u64)> = ch["blocks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|b| Some((b["path"].as_str()?.to_owned(), b["block"].as_u64()?)))
            .collect();
        if picks.is_empty() {
            eprintln!("    block proofs: the site named no blocks");
            return Ok(None);
        }
        let plen = ch["pieceLength"]
            .as_u64()
            .ok_or_else(|| Error::Unreadable("no pieceLength".into()))?;
        let meta = crate::torrent::TorrentMeta::parse(torrent)?;
        if plen != meta.piece_length {
            return Err(Error::Unreadable(
                "pieceLength does not match torrent".into(),
            ));
        }
        let id = ch["challengeId"].clone();
        let sib = siblings(blocks, &picks, plen)?;
        let parts: Vec<&[u8]> = if sib.is_empty() {
            vec![&[][..]]
        } else {
            sib.chunks(PART_BYTES).collect()
        };
        for (n, part) in parts.iter().enumerate() {
            let body = json!({"challengeId": id, "part": n, "siblings": data_encoding::BASE64.encode(part)});
            let (status, reply) = site.post_json(key, "/api/block-proofs", &body, 120).await?;
            if status != 200 {
                return Err(Error::Other(format!(
                    "part {n}: HTTP {status}: {}",
                    reply["error"].as_str().unwrap_or("not saved")
                )));
            }
        }
        eprintln!("    block proofs: {} blocks", picks.len());
        Ok(Some(parts.len()))
    };
    match run.await {
        Ok(None) => json!({}),
        Ok(Some(n)) => json!({"blockProofParts": n}),
        Err(e) => {
            let msg = printable(&e.to_string()).into_owned();
            eprintln!("    block proofs failed ({msg}); submitting without them");
            json!({"blockProofsError": msg})
        }
    }
}

#[cfg(test)]
mod env_tests {
    use super::enabled_in;
    use crate::config::test_env;

    #[test]
    fn pf_no_block_proofs_turns_them_off() {
        assert!(enabled_in(&test_env(&[])));
        assert!(enabled_in(&test_env(&[("PF_NO_BLOCK_PROOFS", "0")])));
        assert!(!enabled_in(&test_env(&[("PF_NO_BLOCK_PROOFS", "1")])));
    }
}
