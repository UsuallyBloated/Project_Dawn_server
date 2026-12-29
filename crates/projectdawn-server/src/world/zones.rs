//! Static zone-camp data. Source of truth lives in
//! `data/zone_camps.toml` (embedded at compile time via `include_str!`).
//!
//! Ported from `Project_Dawn/data/zone_data.gd` (`STARTER_ZONE_CAMPS`).
//! The game client used to instantiate `EnemySpawner` nodes from that
//! array at scene-ready; with server-authoritative enemies (Track 5),
//! the server owns all spawn-point state.
//!
//! Parse failure is a programmer error — `load_camps()` panics with a
//! useful message rather than returning a Result. The file is embedded
//! in the binary, so a parse failure can only happen if someone edits
//! the TOML to be malformed and the corresponding test below was
//! deleted or skipped. A table that reads but would misbehave (a key
//! nobody knows, an `assist` that is no range) is refused the same way.
//!
//! Coordinates are world-space (Vector3 in Godot — y is up). The
//! `spawns` arrays carry the canonical positions; `radius` adds an
//! XZ jitter when the spawn point fires.

use serde::Deserialize;

const ZONE_CAMPS_TOML: &str = include_str!("../../data/zone_camps.toml");

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ZoneCampsFile {
    default_radius: f32,
    default_respawn: f32,
    #[serde(rename = "camp")]
    camps: Vec<RawCamp>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCamp {
    #[allow(dead_code)] // descriptive only; not consumed by the runtime
    desc: String,
    mob: MobTemplate,
    spawns: Vec<[f32; 3]>,
    radius: Option<f32>,
    respawn: Option<f32>,
}

/// One mob archetype as authored in `zone_camps.toml`. Replicates the
/// `Enemy` node's authored exports for the fields the server simulates.
/// Fields beyond this set (resistances, caster spell damage, healer
/// flee threshold) are not represented in the starter camps and will
/// be added as later zones introduce them.
///
/// A key that is none of these is refused where the table is read (here and
/// in `roam.rs`): a misspelt `assist` or `opens_doors` would otherwise be a
/// creature that quietly does not do what its table says.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MobTemplate {
    pub name: String,
    pub level: u32,
    pub hp: f32,
    pub dmg: i32,
    /// LEGACY / unused: per-kill XP is now computed from `level` via the EQ
    /// quadratic `progression::kill_xp` (mob_level^2 * ZEM), not this flat
    /// constant. Kept (defaulted) so existing `zone_camps.toml` entries still
    /// parse; safe to drop from the data in a later content pass.
    #[serde(default)]
    #[allow(dead_code)]
    pub xp: i32,
    pub speed: f32,
    pub aggro: f32,
    /// Optional override; defaults to `aggro * 2.0` if missing.
    pub leash: Option<f32>,
    /// Optional override; defaults to `1.8` (matches `Enemy.melee_range`).
    pub melee_range: Option<f32>,
    /// Optional override; defaults to `2.5` (matches `Enemy.attack_interval`).
    pub attack_interval: Option<f32>,
    /// Named / boss mob id, looked up in `named_mobs.toml`. When set, the
    /// mob spawns with that entry's stat multipliers, enrage behaviour and
    /// guaranteed / rare drops applied on top of this template. An unknown or
    /// missing id simply behaves like an ordinary mob.
    #[serde(default)]
    pub named_id: Option<String>,
    /// The faction this mob belongs to (`factions.toml`); a kill costs the
    /// killer standing with it and pays half to its enemies. None means the
    /// kill moves no standing at all (`world/factions.rs`).
    #[serde(default)]
    pub faction: Option<String>,
    /// The mob's alignment tier for the killer's alignment delta
    /// (`world/alignment.rs::kill_delta`): "undead", "bad", "evil", "good",
    /// "exalted", "innocent" or "neutral" (the default, which moves nothing).
    #[serde(default)]
    pub alignment: Option<String>,
    /// Optional override of the derived faction hit (4 + level, x3 named).
    #[serde(default)]
    pub faction_hit: Option<f32>,
    /// Whether it opens a shut door in its way; left out, its faction says
    /// (`MobTemplate::opens_doors`).
    #[serde(default)]
    pub opens_doors: Option<bool>,
    /// How far off, in metres, it comes to the help of a creature of its own
    /// faction that is in a fight (`entity/assist.rs`). Left out, it helps
    /// nobody: who helps is set creature by creature (the user, 2026-12-28:
    /// humanoids and intelligent creatures do, undead and animals typically
    /// do not), never by its faction.
    #[serde(default)]
    pub assist: Option<f32>,
}

/// The faction every animal belongs to (`factions.toml`).
const ANIMALS: &str = "wildlife";

impl MobTemplate {
    /// Humanoids and the undead open a shut door in their way, and animals do
    /// not (the user's call, 2026-12-22; EQEmu's default). An animal is a
    /// creature of the wildlife faction. One of no faction at all (a practice
    /// dummy, a summoned wolf) is left standing at the door.
    pub fn opens_doors(&self) -> bool {
        self.opens_doors
            .unwrap_or_else(|| self.faction.as_deref().is_some_and(|f| f != ANIMALS))
    }
}

/// One spawn-point definition. The `SpawnPoint` runtime type in
/// `spawn_points.rs` wraps this with mutable respawn-timer state.
#[derive(Debug, Clone)]
pub struct CampSpawn {
    pub pos: [f32; 3],
    pub radius: f32,
    pub respawn_secs: f32,
    pub mob: MobTemplate,
}

/// Parses the embedded TOML and flattens it into one `CampSpawn` per
/// authored spawn position. Order is preserved from the file so spawn
/// ids are deterministic across server restarts.
pub fn load_camps() -> Vec<CampSpawn> {
    // Shipped data that does not read, or that would misbehave, stops the
    // boot.
    parse_camps(ZONE_CAMPS_TOML)
        .unwrap_or_else(|e| panic!("zone_camps.toml must be valid; fix the embedded file: {e}"))
}

/// A camp table as text, flattened; or what is wrong with it.
fn parse_camps(text: &str) -> Result<Vec<CampSpawn>, String> {
    let parsed: ZoneCampsFile = toml::from_str(text).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for camp in parsed.camps {
        if let Some(fault) = assist_fault(&camp.mob) {
            return Err(fault);
        }
        let radius = camp.radius.unwrap_or(parsed.default_radius);
        let respawn = camp.respawn.unwrap_or(parsed.default_respawn);
        for pos in camp.spawns {
            out.push(CampSpawn {
                pos,
                radius,
                respawn_secs: respawn,
                mob: camp.mob.clone(),
            });
        }
    }
    Ok(out)
}

/// The template a camp, or the roam table (`roam.rs`), spawns under `name`,
/// for a dev spawn of the same mob (the Test Panel sends the display name):
/// a GM's test mob answers for its kills as the camp's does (its faction and
/// alignment tier) and helps its own kind as the camp's does (its `assist`).
/// A named mob is found by its `named_id` (its camp template carries the
/// base name, "Dire Wolf" for Rotfang, never the display name the panel
/// sends); any other by its name. None for a mob neither table spawns.
///
/// It reads both tables, so it is asked once a spawn.
pub fn camp_mob(name: &str, named_id: Option<&str>) -> Option<MobTemplate> {
    let camps = load_camps();
    // The wanderers of the roam table answer by name as the camps' mobs do.
    let roamers = crate::world::roam::load(None);
    camps
        .iter()
        .map(|c| &c.mob)
        .chain(roamers.iter().map(|r| &r.mob))
        .find(|mob| match named_id {
            Some(id) => mob.named_id.as_deref() == Some(id),
            None => mob.name == name,
        })
        .cloned()
}

/// The furthest a creature's `assist` may be set. Past its own sight of a
/// fight it would be no range at all, and a camp that came from 100 m would
/// be every camp near it.
pub const ASSIST_RANGE_MOST: f32 = 40.0;

/// What is wrong with a template's `assist`, if anything: it is a range in
/// metres, and a creature of no faction has no kind to help.
pub fn assist_fault(mob: &MobTemplate) -> Option<String> {
    let range = mob.assist?;
    // Keep-only-when-in-range, so a number that is none is no range.
    if !(range > 0.0 && range <= ASSIST_RANGE_MOST) {
        return Some(format!(
            "{}: assist = {range} is not a range between 0 and {ASSIST_RANGE_MOST} m",
            mob.name
        ));
    }
    if mob.faction.is_none() {
        return Some(format!(
            "{}: assist = {range} on a creature of no faction, which has no kind to help",
            mob.name
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The faction and alignment tier a dev spawn takes from its camp.
    fn faction_of_camp_mob(name: &str, named_id: Option<&str>) -> (Option<String>, Option<String>) {
        camp_mob(name, named_id)
            .map(|mob| (mob.faction, mob.alignment))
            .unwrap_or((None, None))
    }

    #[test]
    fn a_dev_spawn_takes_its_camps_faction_named_or_not() {
        let own = |a: &str, b: &str| (Some(a.to_string()), Some(b.to_string()));
        assert_eq!(
            faction_of_camp_mob("Gnoll Raider", None),
            own("gnoll_raiders", "bad")
        );
        assert_eq!(
            faction_of_camp_mob("Rotfang", Some("rotfang")),
            own("wildlife", "neutral")
        );
        assert_eq!(
            faction_of_camp_mob("The Undying", Some("the_undying")),
            own("restless_dead", "undead")
        );
        assert_eq!(faction_of_camp_mob("Practice Dummy", None), (None, None));
    }

    /// Who helps its own kind, over every creature the zone spawns (the
    /// user's table of 2026-12-28, `docs/design/mob_navigation.md` section 6
    /// in the client repo): the gnolls and the bandits, each from 15 m; none
    /// of the dead, and no animal. Change the table and this test together,
    /// and only on the user's word.
    #[test]
    fn gnolls_and_bandits_help_their_kind_and_the_dead_and_animals_do_not() {
        let camps = load_camps();
        let roamers = crate::world::roam::load(None);
        let approved: std::collections::BTreeMap<&str, f32> = [
            ("Bandit Scout", 15.0),
            ("Gnoll Brute", 15.0),
            ("Gnoll Raider", 15.0),
        ]
        .into_iter()
        .collect();
        let mut helps = std::collections::BTreeMap::new();
        let mut aloof = std::collections::BTreeSet::new();
        let now = std::time::Instant::now();
        for mob in camps
            .iter()
            .map(|c| &c.mob)
            .chain(roamers.iter().map(|r| &r.mob))
        {
            assert_eq!(assist_fault(mob), None);
            // Every template, not the last of a name: the Brutes' camp and
            // Greth's den both spawn a "Gnoll Brute".
            assert_eq!(
                mob.assist,
                approved.get(mob.name.as_str()).copied(),
                "{} (named {:?})",
                mob.name,
                mob.named_id
            );
            // One that helps sets out for somebody within nine tenths of its
            // leash. `assist.rs`, the play sheet and the design note all say
            // "about 31 m", which is this floor: change them with it.
            if mob.assist.is_some() {
                let pos = crate::world::connection::Vec3f::ZERO;
                let it = crate::world::entity::Entity::from_spawn(0, pos, mob.clone(), now);
                assert_eq!(
                    it.leash_range(),
                    crate::world::MIN_LEASH_RANGE,
                    "{}: its leash",
                    mob.name
                );
            }
            match mob.assist {
                Some(range) => {
                    helps.insert(mob.name.as_str(), range);
                }
                None => {
                    aloof.insert(mob.name.as_str());
                }
            }
            let kind = mob.faction.as_deref();
            if kind == Some("restless_dead") || kind == Some(ANIMALS) {
                assert_eq!(mob.assist, None, "{} helps nobody", mob.name);
            }
        }
        assert_eq!(helps, approved);
        // Every template of a name that helps does (Greth's den spawns a
        // Gnoll Brute too), and the dead and the animals are all there.
        assert!(helps.keys().all(|name| !aloof.contains(name)));
        for name in [
            "Decrepit Skeleton",
            "Barrow Zombie",
            "Ancient Wraith",
            "Barrow Shade",
            "Grey Wolf",
            "Dire Wolf",
            "Plague Rat",
            "Giant Spider",
            "Hill Wolf",
        ] {
            assert!(aloof.contains(name), "{name} helps nobody: {aloof:?}");
        }
        // Neither pet helps anybody: a pet is its owner's.
        let pet = |kind: &str| crate::world::pet_templates::lookup(kind).expect("a pet");
        assert!(pet("skeleton").assist.is_none() && pet("warder").assist.is_none());
        for faction in ["gnoll_raiders", "bandits", "restless_dead"] {
            assert!(
                crate::world::factions::lookup(faction).is_some(),
                "{faction} is a faction"
            );
        }
    }

    /// A GM's test mob helps its kind as the camp's does, named or not.
    #[test]
    fn a_dev_spawn_helps_its_kind_as_its_camp_does() {
        let assist = |name: &str, named_id: Option<&str>| {
            camp_mob(name, named_id).and_then(|mob| mob.assist)
        };
        assert_eq!(assist("Gnoll Raider", None), Some(15.0));
        assert_eq!(assist("Gnoll Brute", None), Some(15.0));
        assert_eq!(assist("Bandit Scout", None), Some(15.0));
        assert_eq!(assist("Greth Bonecrusher", Some("greth")), Some(15.0));
        assert_eq!(assist("Grey Wolf", None), None);
        assert_eq!(assist("Rotfang", Some("rotfang")), None);
        assert_eq!(assist("Practice Dummy", None), None);
    }

    /// A range that is no range, or one on a creature with no kind to help,
    /// is refused where the data is read.
    #[test]
    fn an_assist_that_is_no_range_is_a_fault() {
        let gnoll = |assist: Option<f32>, faction: Option<&str>| {
            let mut mob = load_camps()
                .into_iter()
                .find(|c| c.mob.name == "Gnoll Raider")
                .expect("a Gnoll Raider camp")
                .mob;
            mob.assist = assist;
            mob.faction = faction.map(str::to_string);
            mob
        };
        let kind = Some("gnoll_raiders");
        assert_eq!(assist_fault(&gnoll(None, kind)), None);
        assert_eq!(assist_fault(&gnoll(None, None)), None);
        assert_eq!(assist_fault(&gnoll(Some(15.0), kind)), None);
        assert_eq!(assist_fault(&gnoll(Some(ASSIST_RANGE_MOST), kind)), None);
        for bad in [0.0, -5.0, f32::NAN, f32::INFINITY, ASSIST_RANGE_MOST + 0.1] {
            assert!(
                assist_fault(&gnoll(Some(bad), kind)).is_some(),
                "assist = {bad} is no range"
            );
        }
        assert!(assist_fault(&gnoll(Some(15.0), None)).is_some());
    }

    /// A key the table's reader does not know is refused, in a creature and
    /// in a camp: a misspelt one is never a setting quietly left off.
    #[test]
    fn a_key_that_is_misspelt_is_refused() {
        let ok = r#"
            default_radius = 2.0
            default_respawn = 60.0
            [[camp]]
            desc = "x"
            mob = { name = "Test Gnoll", level = 3, hp = 36.0, dmg = 7, speed = 3.0, aggro = 14.0, faction = "gnoll_raiders", assist = 15.0 }
            spawns = [[0.0, 0.0, 0.0]]
            respawn = 30.0
        "#;
        let camps = parse_camps(ok).expect("a good table reads");
        assert_eq!(camps.len(), 1);
        assert_eq!(camps[0].mob.assist, Some(15.0));
        assert_eq!((camps[0].radius, camps[0].respawn_secs), (2.0, 30.0));
        for text in [
            ok.replace("assist = 15.0", "asist = 15.0"),
            ok.replace("assist = 15.0", "assists = 15.0"),
            ok.replace("respawn = 30.0", "respwan = 30.0"),
            ok.replace("default_radius", "default_raduis"),
            // (That one is refused for the key it lacks. This one lacks none.)
            ok.replace(
                "default_radius = 2.0",
                "default_radius = 2.0\ndefault_reach = 9.0",
            ),
            format!("{ok}\n[[cmap]]\ndesc = \"x\"\n"),
            // And one that reads but would misbehave (`assist_fault`).
            ok.replace("assist = 15.0", "assist = 0.0"),
            ok.replace("faction = \"gnoll_raiders\", ", ""),
        ] {
            assert!(parse_camps(&text).is_err(), "should be refused:\n{text}");
        }
    }

    /// Who opens a door, over every creature the zone spawns and both pets.
    #[test]
    fn whatever_walks_on_two_legs_opens_doors_and_animals_do_not() {
        let mut openers = std::collections::BTreeSet::new();
        let mut held = std::collections::BTreeSet::new();
        let camps = load_camps();
        let roamers = crate::world::roam::load(None);
        for mob in camps
            .iter()
            .map(|c| &c.mob)
            .chain(roamers.iter().map(|r| &r.mob))
        {
            if mob.opens_doors() {
                openers.insert(mob.name.as_str());
            } else {
                held.insert(mob.name.as_str());
            }
        }
        for name in [
            "Gnoll Raider",
            "Bandit Scout",
            "Decrepit Skeleton",
            "Barrow Shade",
        ] {
            assert!(openers.contains(name), "{name} opens doors: {openers:?}");
        }
        for name in [
            "Plague Rat",
            "Grey Wolf",
            "Giant Spider",
            "Cave Bat",
            "Hill Wolf",
        ] {
            assert!(held.contains(name), "{name} does not: {held:?}");
        }
        assert!(openers.is_disjoint(&held));
        let pet = |kind: &str| crate::world::pet_templates::lookup(kind).expect("a pet");
        assert!(pet("skeleton").opens_doors() && !pet("warder").opens_doors());
        assert!(
            crate::world::factions::lookup(ANIMALS).is_some(),
            "{ANIMALS} is a faction"
        );
    }

    #[test]
    fn embedded_toml_parses() {
        let camps = load_camps();
        assert!(
            !camps.is_empty(),
            "embedded zone_camps.toml produced zero spawn points"
        );
    }

    #[test]
    fn starter_camps_match_expected_shape() {
        // The phase 4 layout (2026-09-10): 21 camps (16 ordinary + 5 named
        // dens) with 54 spawn positions and 16 distinct mob names (each den
        // reuses its escort camp's template name, so a missing named_id
        // degrades to an ordinary mob). If this changes, change it
        // intentionally — the design doc is the client repo's
        // docs/design/phase4_content_plan.md.
        let camps = load_camps();
        assert_eq!(camps.len(), 54, "starter zone spawn-point count drifted");
        let names: std::collections::HashSet<&str> =
            camps.iter().map(|c| c.mob.name.as_str()).collect();
        assert_eq!(names.len(), 16, "starter zone mob-type count drifted");
    }

    #[test]
    fn every_named_mob_is_placed_exactly_once() {
        // The five authored named mobs each get one single-spawn den. A
        // named_id here that named_mobs.toml doesn't know would silently
        // spawn an ordinary mob, so pin the linkage from this side too.
        let camps = load_camps();
        let placed: Vec<&str> = camps
            .iter()
            .filter_map(|c| c.mob.named_id.as_deref())
            .collect();
        for id in [
            "sable",
            "rotfang",
            "ancient_crawler",
            "greth",
            "the_undying",
        ] {
            assert_eq!(
                placed.iter().filter(|p| **p == id).count(),
                1,
                "named mob {id:?} should be placed exactly once"
            );
        }
        assert_eq!(placed.len(), 5, "unexpected extra named placements");
    }
}
