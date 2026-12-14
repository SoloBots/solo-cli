//! `solo gc`: listen for RoboCup GameController broadcasts.
//!
//! The packet layout follows `RoboCupGameControlData.h` (version 20) from the
//! RoboCup Humanoid League GameController. All multi-byte fields are little endian.

use std::io;
use std::net::{Ipv4Addr, UdpSocket};
use std::time::Duration;

use anyhow::{Context, Result};
use clap::Args;

use crate::interrupt;

pub const GAMECONTROLLER_DATA_PORT: u16 = 3838;
pub const GAMECONTROLLER_STRUCT_HEADER: &[u8; 4] = b"RGme";
pub const GAMECONTROLLER_STRUCT_VERSION: u8 = 20;
/// Robots per team in every packet, regardless of how many actually play.
pub const MAX_NUM_PLAYERS: usize = 20;

#[derive(Args, Debug, Clone)]
pub struct GcArgs {
    /// UDP port to listen on
    #[arg(long, default_value_t = GAMECONTROLLER_DATA_PORT)]
    pub port: u16,
}

pub fn run(args: &GcArgs) -> Result<()> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, args.port))
        .with_context(|| format!("could not listen on UDP port {}", args.port))?;
    println!(
        "📡 Listening for GameController packets on port {} (Ctrl+C to stop)",
        args.port
    );

    // Wake up regularly to notice Ctrl+C in the interactive session.
    socket.set_read_timeout(Some(Duration::from_millis(200)))?;

    let mut buf = [0u8; 2048];
    loop {
        if interrupt::pressed() {
            println!("⏹️  Stopped listening");
            return Ok(());
        }
        let (len, src) = match socket.recv_from(&mut buf) {
            Ok(received) => received,
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(err) => return Err(err.into()),
        };
        let Some(data) = GameControlData::parse(&buf[..len]) else {
            continue;
        };
        let [home, away] = &data.teams;
        println!(
            "[{src}] {:>4}s left | state {} | team {} {} - {} team {}",
            data.secs_remaining,
            data.state,
            home.team_number,
            home.score,
            away.score,
            away.team_number,
        );
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RobotInfo {
    pub penalty: u8,
    pub secs_till_unpenalised: u8,
    pub cautions: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamInfo {
    pub team_number: u8,
    pub field_player_colour: u8,
    pub goalkeeper_colour: u8,
    pub goalkeeper: u8,
    pub score: u8,
    pub penalty_shot: u8,
    pub single_shots: u16,
    pub message_budget: u16,
    pub players: Vec<RobotInfo>,
}

/// One decoded GameController packet. Fields mirror the C struct one to one,
/// so not all of them are used yet.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameControlData {
    pub packet_number: u8,
    pub players_per_team: u8,
    pub competition_type: u8,
    pub stopped: bool,
    pub game_phase: u8,
    pub state: u8,
    pub set_play: u8,
    pub first_half: bool,
    pub kicking_team: u8,
    pub secs_remaining: i16,
    pub secondary_time: i16,
    pub teams: [TeamInfo; 2],
}

impl GameControlData {
    /// Decodes a packet. Returns `None` if it is too short or has the wrong header or version.
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let mut r = Reader(bytes);

        if r.take::<4>()? != *GAMECONTROLLER_STRUCT_HEADER
            || r.u8()? != GAMECONTROLLER_STRUCT_VERSION
        {
            return None;
        }

        Some(Self {
            packet_number: r.u8()?,
            players_per_team: r.u8()?,
            competition_type: r.u8()?,
            stopped: r.u8()? != 0,
            game_phase: r.u8()?,
            state: r.u8()?,
            set_play: r.u8()?,
            first_half: r.u8()? != 0,
            kicking_team: r.u8()?,
            secs_remaining: r.i16()?,
            secondary_time: r.i16()?,
            teams: [r.team()?, r.team()?],
        })
    }
}

/// Cursor over a byte slice that fails with `None` once the input runs out.
struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (head, rest) = self.0.split_first_chunk::<N>()?;
        self.0 = rest;
        Some(*head)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take::<1>().map(|[b]| b)
    }

    fn u16(&mut self) -> Option<u16> {
        self.take().map(u16::from_le_bytes)
    }

    fn i16(&mut self) -> Option<i16> {
        self.take().map(i16::from_le_bytes)
    }

    fn team(&mut self) -> Option<TeamInfo> {
        Some(TeamInfo {
            team_number: self.u8()?,
            field_player_colour: self.u8()?,
            goalkeeper_colour: self.u8()?,
            goalkeeper: self.u8()?,
            score: self.u8()?,
            penalty_shot: self.u8()?,
            single_shots: self.u16()?,
            message_budget: self.u16()?,
            players: (0..MAX_NUM_PLAYERS)
                .map(|_| {
                    Some(RobotInfo {
                        penalty: self.u8()?,
                        secs_till_unpenalised: self.u8()?,
                        cautions: self.u8()?,
                    })
                })
                .collect::<Option<_>>()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn team_bytes(number: u8, score: u8) -> Vec<u8> {
        let mut bytes = vec![number, 0, 1, 1, score, 0];
        bytes.extend(3u16.to_le_bytes());
        bytes.extend(1200u16.to_le_bytes());
        bytes.extend([0u8; MAX_NUM_PLAYERS * 3]);
        bytes
    }

    fn packet() -> Vec<u8> {
        let mut bytes = GAMECONTROLLER_STRUCT_HEADER.to_vec();
        bytes.extend([GAMECONTROLLER_STRUCT_VERSION, 7, 5, 0, 0, 0, 3, 0, 1, 12]);
        bytes.extend(300i16.to_le_bytes());
        bytes.extend((-5i16).to_le_bytes());
        bytes.extend(team_bytes(12, 2));
        bytes.extend(team_bytes(34, 1));
        bytes
    }

    #[test]
    fn parses_a_valid_packet() {
        let data = GameControlData::parse(&packet()).expect("valid packet");
        assert_eq!(data.packet_number, 7);
        assert_eq!(data.state, 3);
        assert!(data.first_half);
        assert_eq!(data.secs_remaining, 300);
        assert_eq!(data.secondary_time, -5);
        assert_eq!(data.teams[0].team_number, 12);
        assert_eq!(data.teams[0].score, 2);
        assert_eq!(data.teams[0].message_budget, 1200);
        assert_eq!(data.teams[1].team_number, 34);
        assert_eq!(data.teams[1].players.len(), MAX_NUM_PLAYERS);
    }

    #[test]
    fn rejects_truncated_packets() {
        let bytes = packet();
        assert!(GameControlData::parse(&bytes[..bytes.len() - 1]).is_none());
    }

    #[test]
    fn rejects_wrong_header_or_version() {
        let mut bytes = packet();
        bytes[0] = b'X';
        assert!(GameControlData::parse(&bytes).is_none());

        let mut bytes = packet();
        bytes[4] = GAMECONTROLLER_STRUCT_VERSION + 1;
        assert!(GameControlData::parse(&bytes).is_none());
    }
}
