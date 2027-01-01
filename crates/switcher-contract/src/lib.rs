//! Offline process and byte-stream contracts for Switcher on Linux.

#![cfg(target_os = "linux")]

use std::time::Duration;

pub mod process;
pub mod relay;

const TIMEOUT: Duration = Duration::from_secs(5);

/// The first point where the received stream differs from the sent stream.
#[derive(Debug, PartialEq, Eq)]
pub enum ByteDifference {
    Changed {
        offset: usize,
        sent: u8,
        received: u8,
    },
    Missing {
        offset: usize,
        sent: u8,
    },
    Extra {
        offset: usize,
        received: u8,
    },
}

pub fn compare_bytes(sent: &[u8], received: &[u8]) -> Option<ByteDifference> {
    let common = sent.len().min(received.len());
    if let Some(offset) = sent.iter().zip(received).position(|(a, b)| a != b) {
        return Some(ByteDifference::Changed {
            offset,
            sent: sent[offset],
            received: received[offset],
        });
    }
    if let Some(&sent) = sent.get(common) {
        return Some(ByteDifference::Missing {
            offset: common,
            sent,
        });
    }
    received.get(common).map(|&received| ByteDifference::Extra {
        offset: common,
        received,
    })
}
