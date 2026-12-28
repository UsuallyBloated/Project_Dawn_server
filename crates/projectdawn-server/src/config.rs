//! Server config. Source of truth: env vars, with optional `config.toml`
//! fallback.

use anyhow::Result;
use std::env;

/// The oldest client build this server lets log in, compiled in. The host's
/// `PROJECTDAWN_MIN_CLIENT_VERSION` can raise the minimum above it and never
/// lower it ([`effective_min_client_version`]), so a wire change that needs a
/// cut-over cannot be deployed without one: the host ran at 0.1.0 for a month
/// after 0.2.0 was asked for, because the line in its `.env` was a step
/// somebody had to remember.
///
/// Raise it, together with the client's `NetProtocol.CLIENT_VERSION` (the
/// client's `tools/check_constant_lockstep.gd` holds the two equal), with any
/// change to a wire enum that is not a pure append, and with any change to
/// what stands where in the zone that an older client would draw wrongly. The
/// client draws the ground and the scenery from files of its own, and nothing
/// on the wire compares them with this server's (`data/terrain.toml`,
/// `data/obstacles.bin`): an older client would show the old world while this
/// server stops its body at the new one's walls, which nobody can see. The
/// world protocol id refuses nobody: the client takes it from the connect
/// token this server mints (the note on `protocol::world::WORLD_PROTOCOL_ID`).
///
/// 0.3.0: PD_W0032 took three variants out of the middle of `ClientWorldMsg`
/// (2026-11-29), so an older wire layer and this server disagree about every
/// client message from `UseConsumable` onward.
///
/// 0.4.0: the town rebuilt at 100 m (2026-12-01). A 0.3.0 client draws the
/// old 180 m town, walls and houses and all, over this server's.
///
/// 0.5.0: the broken ground, the water, the scenery that is stood on (2026-12-10).
/// A 0.4.0 client draws a zone with no cliffs, crags, lakes, river, bridge or
/// tors, and has no swimming, breath or poses (PD_W0033): it would walk into
/// water this server swims it through and stand on ground that is not there.
///
/// 0.5.1: every solid in a body's way is stood on (2026-12-11). A 0.5.0 client
/// takes a barrel, a crate or a wall for a column a jump cannot land on, where
/// this server stands the body on its top: the two would part at every one.
///
/// 0.6.0: the Coldrun across the zone, the town on its rise, the Great Tor
/// (2026-12-14). A 0.5.1 client draws the town 10 m under where this server
/// stands everyone in it, no river, gorge or pools, and no Great Tor: it would
/// walk through water and rock it cannot see.
///
/// 0.7.0: the coast and the open sea (2026-12-16). A 0.6.0 client draws
/// mountains where this server holds the Sundered Bay, has no floor below 0 and
/// no Mere Outflow, and speaks PD_W0033: it would stand on rock over water this
/// server swims it through, and never be told it is tiring in the open sea.
///
/// 0.9.0: Coldrun, the harbour town under the Anvil (2026-12-17); 0.8.0 is
/// the hosting branch's, for TLS and invites. A 0.7.0 client draws the town
/// at the crossroads and open shore where this server stands Coldrun's walls,
/// terraces and quay, and the starter spawn, every NPC and four camps where
/// that build has none: it would walk into walls it cannot see.
///
/// 0.9.1: Coldrun's fixes (2026-12-17): its crates and barrels moved apart and
/// the quay's and keep's steps rebuilt. A 0.9.0 client draws the cargo where
/// this server no longer stands it: it would stop at crates it cannot see and
/// walk through the ones it does.
///
/// 0.9.2: The Abstention, the merchant ship at Coldrun's middle pier
/// (2026-12-18). A 0.9.1 client draws open water where this server stands her
/// hull and decks.
///
/// 0.9.3: the fallen lie where they fell (2026-12-19): the skeletons and bone
/// piles of the zone re-posed and laid along their slopes, the beach's boat out
/// of the smithy's doorway, carts and lobster pots on the quay, milestones as
/// slabs. A 0.9.2 client draws the old ones where this server has none.
///
/// 0.9.4: the camps, dens and lairs rebuilt (2026-12-20): caves a body walks
/// into, the bandits' palisade, the Festering Mound, the spiders' catch and the
/// Crawler's burrow. A 0.9.3 client draws solid heaps where this server has a
/// way in, and open ground where it has walls.
///
/// 0.10.0: the valley, a whole new zone round Coldrun (2026-12-22). A 0.9.4
/// client draws the old hills, roads, rivers and camps where this server has
/// other ground altogether: it would walk through the air and into cliffs.
///
/// 0.11.0: Coldrun's insides and its doors (2026-12-22, `PD_W0035`). A 0.10.0
/// client draws shut shells where this server has rooms, floors and stairs,
/// and has no way to open a door.
///
/// 0.12.0: vehicles (`PD_W0036`). A client before it has no vehicle in it: it
/// would draw a rider standing in the air, and its wire layer reads the breath
/// message as the old one.
///
/// 0.13.0: the public host (the hosting branch): the auth socket behind TLS
/// (`wss://` for any server that is not local) and registration by invite
/// code. The branch took 0.8.0 first, and the deploy branch has since passed
/// it. A 0.12.0 client speaks plain `ws://` to a host name and sends no
/// invite, so it can neither reach the auth service through the TLS proxy nor
/// make an account; turned away at login with the out-of-date line instead.
///
/// The version is the client's own word, so this turns an honest out-of-date
/// build away at login with a line it can show; it is not a security control.
/// A client that lies about its version meets what a stale wire layer meets:
/// it cannot get into the world.
pub const MIN_CLIENT_VERSION: &str = "0.13.0";

/// The minimum client version in force: the compiled [`MIN_CLIENT_VERSION`],
/// or the host's setting when that is higher. A host setting that is not a
/// version is an error, as it always was; one below the compiled minimum is
/// overruled (`main` says so at boot).
pub fn effective_min_client_version(host_setting: Option<&str>) -> Result<semver::Version> {
    let compiled = semver::Version::parse(MIN_CLIENT_VERSION).ok_or_else(|| {
        anyhow::anyhow!("MIN_CLIENT_VERSION is not a version: {MIN_CLIENT_VERSION}")
    })?;
    let Some(raw) = host_setting else {
        return Ok(compiled);
    };
    let asked = semver::Version::parse(raw)
        .ok_or_else(|| anyhow::anyhow!("invalid PROJECTDAWN_MIN_CLIENT_VERSION: {raw}"))?;
    Ok(if asked.at_least(&compiled) {
        asked
    } else {
        compiled
    })
}

#[derive(Debug, Clone)]
pub struct Config {
    pub auth_bind: String,
    /// What the renet UDP listener binds to. Always 0.0.0.0 in production
    /// so loopback + Tailscale both accept packets on this port.
    pub world_bind: String,
    /// What we *advertise* to clients in `LoginOk.world_endpoint` — must be
    /// reachable from the client machine (loopback for local dev, tailnet
    /// IP for friends-only alpha, public DNS later).
    pub world_endpoint: String,
    pub database_url: String,
    /// The oldest client version the auth service lets log in. For a running
    /// server, never below the compiled [`MIN_CLIENT_VERSION`].
    pub min_client_version: semver::Version,
    /// 32-byte private key for renet `Secure` connection tokens. Shared by
    /// the auth (mints tokens) and world (validates) services.
    pub netcode_private_key: NetcodeKey,
    /// Whether casts can fizzle (`cast_gate::roll_fizzle`). Always on for a
    /// running server, with no env var to turn it off: only the integration
    /// harness sets it false, so its hundred single-cast tests are not a coin
    /// flip each, and turns it back on for the one test that is about fizzles.
    pub fizzles: bool,
    /// A chat line that makes the server panic while handling it. Never set on
    /// a running server (no env var reads it): only the integration harness
    /// sets it, to prove that a panic while handling one client's message
    /// drops that client and leaves the world running for everyone else.
    pub panic_probe: Option<String>,
    /// The ground the world runs on (`world::terrain`). None, the compiled
    /// `terrain.toml`, for a running server; only the integration harness
    /// hands in a ramp or a ridge to prove the pinning and the sight rules.
    pub terrain: Option<std::sync::Arc<crate::world::terrain::Terrain>>,
    /// What stands on the ground (`world::obstacles`). None, the compiled
    /// `obstacles.bin`, for a running server; only the integration harness
    /// hands in its own (nothing at all for every test that is not about
    /// obstacles, or the zone's trees would stand in every test's way).
    pub obstacles: Option<std::sync::Arc<crate::world::obstacles::Obstacles>>,
    /// Whether the wandering wildlife of the roam table spawns
    /// (`world::roam`). On unless `PD_NO_ROAMERS=1` is set: the way back,
    /// without a rebuild, if the wilds misbehave. Off, the camps are
    /// untouched and nothing roams. The integration harness turns it off (or
    /// every test would get the zone's animals walking through it) and on,
    /// with a small table of its own, for the tests about roaming.
    pub roamers: bool,
    /// The roam table to run in place of the compiled `zone_roam.toml`. None
    /// for a running server; only the integration harness hands one in.
    pub roam_table: Option<String>,
    /// Where the world loop also writes how long each tick's work took, in
    /// microseconds, beside its own once-a-minute report (`world::health`).
    /// None for a running server; only the integration harness hands one in,
    /// to time a crowded ship with real clients aboard.
    pub tick_times: Option<std::sync::Arc<std::sync::Mutex<Vec<u32>>>>,
}

/// The 32-byte renet netcode private key. A newtype so its `Debug` can never
/// print it, wherever it travels (a `{cfg:?}` in a log line included): anyone
/// holding it can mint connect tokens for any account, GM flag included.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct NetcodeKey(pub [u8; 32]);

impl std::fmt::Debug for NetcodeKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NetcodeKey(<redacted>)")
    }
}

// We don't pull in the `semver` crate yet — implement the bare-minimum
// "is `client` >= `min`" comparison locally.
pub mod semver {
    use std::fmt;

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Version {
        pub major: u32,
        pub minor: u32,
        pub patch: u32,
    }

    impl Version {
        pub fn parse(s: &str) -> Option<Self> {
            let mut parts = s.trim().split('.');
            let major = parts.next()?.parse().ok()?;
            let minor = parts.next()?.parse().ok()?;
            // Ignore pre-release / build metadata.
            let patch_field = parts.next().unwrap_or("0");
            let patch_str = patch_field.split(['-', '+']).next().unwrap_or("0");
            let patch = patch_str.parse().ok()?;
            Some(Self {
                major,
                minor,
                patch,
            })
        }

        pub fn at_least(&self, other: &Self) -> bool {
            (self.major, self.minor, self.patch) >= (other.major, other.minor, other.patch)
        }
    }

    impl fmt::Display for Version {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
        }
    }
}

impl Config {
    pub fn load() -> Result<Self> {
        let auth_bind = env::var("PROJECTDAWN_AUTH_BIND").unwrap_or_else(|_| "0.0.0.0:8765".into());
        let world_bind =
            env::var("PROJECTDAWN_WORLD_BIND").unwrap_or_else(|_| "0.0.0.0:7777".into());
        let world_endpoint =
            env::var("PROJECTDAWN_WORLD_ENDPOINT").unwrap_or_else(|_| "127.0.0.1:7777".into());
        let database_url = env::var("PROJECTDAWN_DATABASE_URL")
            .unwrap_or_else(|_| "sqlite://world.db?mode=rwc".into());
        let host_min = env::var("PROJECTDAWN_MIN_CLIENT_VERSION").ok();
        let min_client_version = effective_min_client_version(host_min.as_deref())?;
        let netcode_private_key = load_netcode_key()?;

        Ok(Self {
            auth_bind,
            world_bind,
            world_endpoint,
            database_url,
            min_client_version,
            netcode_private_key: NetcodeKey(netcode_private_key),
            fizzles: true,
            panic_probe: None,
            terrain: None,
            obstacles: None,
            roamers: env::var("PD_NO_ROAMERS").as_deref() != Ok("1"),
            roam_table: None,
            tick_times: None,
        })
    }
}

/// Required. Refuses to start if missing or malformed — there is no silent
/// default-key fallback. The key is the cryptographic gate on the world
/// listener; a default would mean any process that knows the default could
/// mint accepted tokens.
fn load_netcode_key() -> Result<[u8; 32]> {
    let raw = env::var("PROJECTDAWN_NETCODE_KEY").map_err(|_| {
        anyhow::anyhow!(
            "PROJECTDAWN_NETCODE_KEY is required. Generate one with:\n\
             PowerShell: $env:PROJECTDAWN_NETCODE_KEY = (1..32 | ForEach {{ '{{0:x2}}' -f (Get-Random -Max 256) }}) -join ''\n\
             POSIX:      PROJECTDAWN_NETCODE_KEY=$(openssl rand -hex 32)"
        )
    })?;
    let bytes = hex::decode(raw.trim())
        .map_err(|e| anyhow::anyhow!("PROJECTDAWN_NETCODE_KEY is not valid hex: {e}"))?;
    let arr: [u8; 32] = bytes.try_into().map_err(|v: Vec<u8>| {
        anyhow::anyhow!(
            "PROJECTDAWN_NETCODE_KEY must decode to exactly 32 bytes (got {})",
            v.len()
        )
    })?;
    Ok(arr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_output_never_shows_the_netcode_key() {
        let cfg = Config {
            auth_bind: "127.0.0.1:0".into(),
            world_bind: "127.0.0.1:0".into(),
            world_endpoint: "127.0.0.1:7777".into(),
            database_url: "sqlite::memory:".into(),
            min_client_version: semver::Version {
                major: 0,
                minor: 1,
                patch: 0,
            },
            netcode_private_key: NetcodeKey([0xAB; 32]),
            fizzles: true,
            panic_probe: None,
            terrain: None,
            obstacles: None,
            roamers: true,
            roam_table: None,
            tick_times: None,
        };
        let shown = format!("{cfg:?}");
        assert!(shown.contains("<redacted>"), "{shown}");
        assert!(!shown.contains("171"), "the key's bytes leaked: {shown}");
    }

    fn v(s: &str) -> semver::Version {
        semver::Version::parse(s).expect("a version")
    }

    /// The host's setting can raise the minimum client version and never
    /// lower it: a host that says nothing, or names something older, runs at
    /// the compiled minimum. The R720 named 0.1.0 for a month while the
    /// records said old builds were refused.
    #[test]
    fn the_host_can_raise_the_minimum_client_version_and_never_lower_it() {
        let compiled = v(MIN_CLIENT_VERSION);
        assert_eq!(effective_min_client_version(None).expect("unset"), compiled);
        assert_eq!(
            effective_min_client_version(Some("0.1.0")).expect("lower"),
            compiled,
            "a host setting below the compiled minimum must be overruled"
        );
        assert_eq!(
            effective_min_client_version(Some(MIN_CLIENT_VERSION)).expect("equal"),
            compiled
        );
        assert_eq!(
            effective_min_client_version(Some("9.0.0")).expect("higher"),
            v("9.0.0"),
            "a host may still ask for more than the compiled minimum"
        );
        assert!(
            effective_min_client_version(Some("soon")).is_err(),
            "a setting that is not a version is still an error, not a silent default"
        );
    }

    /// The build before the three wire messages were removed said 0.2.0; the
    /// compiled minimum has to be above it, or the cut-over refuses nobody.
    #[test]
    fn the_compiled_minimum_is_above_the_last_build_with_the_old_wire_enum() {
        let compiled = v(MIN_CLIENT_VERSION);
        assert!(compiled.at_least(&v("0.3.0")), "{compiled}");
        assert!(!v("0.2.0").at_least(&compiled), "0.2.0 would still log in");
    }

    /// The last build that draws the old town says 0.3.0; the compiled
    /// minimum has to be above it, or that build logs in and shows a town
    /// this server does not hold.
    #[test]
    fn the_compiled_minimum_is_above_the_last_build_with_the_old_town() {
        let compiled = v(MIN_CLIENT_VERSION);
        assert!(compiled.at_least(&v("0.4.0")), "{compiled}");
        assert!(!v("0.3.0").at_least(&compiled), "0.3.0 would still log in");
    }

    /// The last build without the broken ground, the water and the standable
    /// scenery says 0.4.0; the compiled minimum has to be above it, or that
    /// build logs in and shows a zone this server does not hold.
    #[test]
    fn the_compiled_minimum_is_above_the_last_build_without_the_water() {
        let compiled = v(MIN_CLIENT_VERSION);
        assert!(compiled.at_least(&v("0.5.0")), "{compiled}");
        assert!(!v("0.4.0").at_least(&compiled), "0.4.0 would still log in");
    }

    /// The last build that stands a body on only the pieces built for it says
    /// 0.5.0; the compiled minimum has to be above it, or that build logs in
    /// and stops at every barrel this server lets a body climb.
    #[test]
    fn the_compiled_minimum_is_above_the_last_build_with_few_tops() {
        let compiled = v(MIN_CLIENT_VERSION);
        assert!(compiled.at_least(&v("0.5.1")), "{compiled}");
        assert!(!v("0.5.0").at_least(&compiled), "0.5.0 would still log in");
    }

    /// The last build without the Coldrun, the raised town and the Great Tor
    /// says 0.5.1; the compiled minimum has to be above it, or that build logs
    /// in and draws the town 10 m under where this server stands it.
    #[test]
    fn the_compiled_minimum_is_above_the_last_build_without_the_coldrun() {
        let compiled = v(MIN_CLIENT_VERSION);
        assert!(compiled.at_least(&v("0.6.0")), "{compiled}");
        assert!(!v("0.5.1").at_least(&compiled), "0.5.1 would still log in");
    }

    /// The last build without the coast, the open sea and the floor at -60 says
    /// 0.6.0; the compiled minimum has to be above it, or that build logs in and
    /// draws mountains where this server holds the bay.
    #[test]
    fn the_compiled_minimum_is_above_the_last_build_without_the_sea() {
        let compiled = v(MIN_CLIENT_VERSION);
        assert!(compiled.at_least(&v("0.7.0")), "{compiled}");
        assert!(!v("0.6.0").at_least(&compiled), "0.6.0 would still log in");
    }

    /// The last build without Coldrun, the harbour town, says 0.7.0 (0.8.0 is
    /// the hosting branch's); the compiled minimum has to be above both, or
    /// that build logs in and draws the old town at the crossroads where this
    /// server stands the Old Watch, and no town by the sea.
    #[test]
    fn the_compiled_minimum_is_above_the_last_build_without_coldrun() {
        let compiled = v(MIN_CLIENT_VERSION);
        assert!(compiled.at_least(&v("0.9.0")), "{compiled}");
        assert!(!v("0.7.0").at_least(&compiled), "0.7.0 would still log in");
        assert!(!v("0.8.0").at_least(&compiled), "0.8.0 would still log in");
    }

    /// The first Coldrun build says 0.9.0; its cargo and steps are not where
    /// this server stands them, so it must be turned away.
    #[test]
    fn the_compiled_minimum_is_above_the_first_coldrun_build() {
        let compiled = v(MIN_CLIENT_VERSION);
        assert!(compiled.at_least(&v("0.9.1")), "{compiled}");
        assert!(!v("0.9.0").at_least(&compiled), "0.9.0 would still log in");
    }

    /// The last build without The Abstention says 0.9.1: it would swim and walk
    /// into a ship it does not draw.
    #[test]
    fn the_compiled_minimum_is_above_the_last_build_without_the_ship() {
        let compiled = v(MIN_CLIENT_VERSION);
        assert!(compiled.at_least(&v("0.9.2")), "{compiled}");
        assert!(!v("0.9.1").at_least(&compiled), "0.9.1 would still log in");
    }

    /// The last build with the old skeletons says 0.9.2: it would step round
    /// bones this server does not have and stop at a cart it does not draw.
    #[test]
    fn the_compiled_minimum_is_above_the_last_build_with_the_old_bones() {
        let compiled = v(MIN_CLIENT_VERSION);
        assert!(compiled.at_least(&v("0.9.3")), "{compiled}");
        assert!(!v("0.9.2").at_least(&compiled), "0.9.2 would still log in");
    }

    /// The last build with the old camps says 0.9.3: it would be stopped by a
    /// palisade it does not draw and see a closed hill where there is a cave.
    #[test]
    fn the_compiled_minimum_is_above_the_last_build_with_the_old_camps() {
        let compiled = v(MIN_CLIENT_VERSION);
        assert!(compiled.at_least(&v("0.9.4")), "{compiled}");
        assert!(!v("0.9.3").at_least(&compiled), "0.9.3 would still log in");
    }

    /// The last build with the old zone says 0.9.4: its whole ground is another
    /// one than this server walks everyone over.
    #[test]
    fn the_compiled_minimum_is_above_the_last_build_with_the_old_zone() {
        let compiled = v(MIN_CLIENT_VERSION);
        assert!(compiled.at_least(&v("0.10.0")), "{compiled}");
        assert!(!v("0.9.4").at_least(&compiled), "0.9.4 would still log in");
    }

    /// The last build without doors says 0.10.0: it would stand before a door
    /// it cannot open and walk up stairs it does not draw.
    #[test]
    fn the_compiled_minimum_is_above_the_last_build_without_doors() {
        let compiled = v(MIN_CLIENT_VERSION);
        assert!(compiled.at_least(&v("0.11.0")), "{compiled}");
        assert!(
            !v("0.10.0").at_least(&compiled),
            "0.10.0 would still log in"
        );
    }

    /// The last build without vehicles says 0.11.0: it would log in and draw a
    /// rider standing in the air, and read the breath message as the old one.
    #[test]
    fn the_compiled_minimum_is_above_the_last_build_without_vehicles() {
        let compiled = v(MIN_CLIENT_VERSION);
        assert!(compiled.at_least(&v("0.12.0")), "{compiled}");
        assert!(
            !v("0.11.0").at_least(&compiled),
            "0.11.0 would still log in"
        );
    }

    /// The last build without TLS and invite codes says 0.12.0; the compiled
    /// minimum has to be above it, or that build logs in over a socket the
    /// public host no longer serves in the clear, with no invite field.
    #[test]
    fn the_compiled_minimum_is_above_the_last_build_without_tls_and_invites() {
        let compiled = v(MIN_CLIENT_VERSION);
        assert!(compiled.at_least(&v("0.13.0")), "{compiled}");
        assert!(
            !v("0.12.0").at_least(&compiled),
            "0.12.0 would still log in"
        );
    }
}
