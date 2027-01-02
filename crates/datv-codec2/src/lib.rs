// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2027 cpicoto

//! Codec 2 voice in a transport stream, as the WW7ATS firmware (tezuka_fw) sends it in channels
//! too narrow for anything else. No player knows it, so [`VoiceToMp2`] decodes it and puts MP2
//! sound in its place; everything else in the stream stays as it is.
//!
//! [`Decoder`] is a port of the decoder of Codec 2 by David Rowe and contributors
//! (https://github.com/drowe67/codec2), LGPL-2.1-only; see the README.

mod codec;
pub mod gen;
mod tables;
mod unit;
mod voice;

pub use codec::{Decoder, Mode, RATE_HZ};
pub use unit::Unit;
pub use voice::VoiceToMp2;
