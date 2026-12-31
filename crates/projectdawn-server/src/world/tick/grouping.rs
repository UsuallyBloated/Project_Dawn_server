//! Group intents (steps 4hb to 4hbc): invites, accepts, leaves, kicks, the loot mode,
//! auto-split notices and leadership, each fanned to the members.

use super::*;

pub(super) fn apply_group_intents(world: &mut WorldState, q: &mut Intents, _now: Instant) {
    let WorldState {
        server,
        connections,
        group_manager,
        loot_bags,
        ..
    } = world;
    let Intents {
        group_invite_intents,
        group_accept_intents,
        group_leave_intents,
        group_kick_intents,
        group_loot_mode_intents,
        group_pass_leadership_intents,
        autosplit_notice_intents,
        ..
    } = q;
    // 4hb. Track 6 sub-task 5 — group-intent processing.
    //      Invite: resolve target_name → char_id, record pending
    //      invite, forward GroupInvited to invitee.
    //      Accept: GroupManager.accept.
    //      Leave: GroupManager.leave; an empty roster to the leaver, and
    //      to who is left when the group ends with it.
    //      Kick: leader-only action; the same for the one removed.
    //      Every live roster goes out once a tick, after all of these
    //      (`refan_stale_rosters`).

    for intent in group_invite_intents.drain(..) {
        // Resolve target by name (case-insensitive). The
        // characters table has a NOCASE collation on name.
        let target_cid = connections
            .iter()
            .find(|(_, c)| c.name.eq_ignore_ascii_case(&intent.target_name))
            .map(|(id, _)| *id);
        let Some(target_cid) = target_cid else {
            tracing::debug!(
                inviter = intent.inviter,
                target = %intent.target_name,
                "GroupInvite — target offline or unknown"
            );
            // A misspelled or offline name otherwise produces nothing at
            // all, on either side.
            handlers::send_refusal(
                &mut *server,
                intent.inviter as ClientId,
                &format!("{} isn't online.", intent.target_name),
            );
            continue;
        };
        if target_cid == intent.inviter {
            handlers::send_refusal(
                &mut *server,
                intent.inviter as ClientId,
                "You cannot invite yourself.",
            );
            continue;
        }
        let from_name = connections
            .get(&(intent.inviter as ClientId))
            .map(|c| c.name.clone())
            .unwrap_or_default();
        let target_name = connections
            .get(&target_cid)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| intent.target_name.clone());
        // Asked first, and only then written down: nobody can take up an
        // invitation they were never shown.
        if !handlers::send_group_invited(&mut *server, target_cid, intent.inviter, from_name) {
            handlers::send_refusal(
                &mut *server,
                intent.inviter as ClientId,
                &format!("{target_name} did not hear that. Try again in a moment."),
            );
            continue;
        }
        let _gid = group_manager.record_invite(intent.inviter as ClientId, target_cid);
        // The inviter is told once the invitation has gone out (the client
        // used to say so itself, whether or not the name was anyone's).
        handlers::send_system_line(
            &mut *server,
            intent.inviter as ClientId,
            &format!("You invite {target_name} to join your group."),
        );
        tracing::info!(
            inviter = intent.inviter,
            invitee = target_cid,
            "GroupInvite recorded; GroupInvited forwarded"
        );
    }

    for intent in group_accept_intents.drain(..) {
        let invitee_cid = intent.invitee as ClientId;
        let from_cid = intent.from as ClientId;
        if let Some(gid) = group_manager.accept(invitee_cid, from_cid) {
            tracing::info!(
                invitee = intent.invitee,
                inviter = intent.from,
                gid,
                "GroupAccept — invitee joined"
            );
            mark_roster_stale(connections, invitee_cid);
            handlers::send_system_line(&mut *server, invitee_cid, "You have joined the group.");
        } else {
            tracing::debug!(
                invitee = intent.invitee,
                inviter = intent.from,
                "GroupAccept rejected (no pending invite / already in a group)"
            );
            handlers::send_refusal(
                &mut *server,
                invitee_cid,
                "That invitation is no longer open.",
            );
        }
    }

    for intent in group_leave_intents.drain(..) {
        let cid = intent.member as ClientId;
        super::looting::settle_turns(loot_bags, connections, group_manager, cid);
        if let Some((gid, remaining, dissolved)) = group_manager.leave(cid) {
            tracing::info!(
                member = intent.member,
                gid,
                remaining = remaining.len(),
                dissolved,
                "GroupLeave processed"
            );
            // The leaver always gets an empty roster so their HUD clears.
            handlers::fan_group_ended(&mut *server, std::slice::from_ref(&cid), gid);
            handlers::send_system_line(&mut *server, cid, "You have left the group.");
            if dissolved {
                // Survivors (0 or 1) also need a dissolution notice
                // so their HUD clears.
                handlers::fan_group_ended(&mut *server, &remaining, gid);
            } else if let Some(member) = remaining.first() {
                mark_roster_stale(connections, *member);
            }
        } else {
            handlers::send_refusal(&mut *server, cid, "You aren't in a group.");
        }
    }

    for intent in group_kick_intents.drain(..) {
        let leader_cid = intent.leader as ClientId;
        let Some(group) = group_manager.group_of(leader_cid) else {
            // Previously no log AND no reply, so a failed /kick was
            // invisible on both sides and untriageable from server.log.
            tracing::debug!(leader = intent.leader, "GroupKick — not in a group");
            handlers::send_refusal(&mut *server, leader_cid, "You aren't in a group.");
            continue;
        };
        if group.leader != leader_cid {
            // Only a forged client reaches this (the UI hides kick for
            // non-leaders), so log for triage but say nothing: a reply is an
            // oracle with no honest beneficiary.
            tracing::debug!(leader = intent.leader, "GroupKick — not the leader");
            continue;
        }
        let gid = group.id;
        // Resolve target name within the group's roster.
        let target_cid: Option<ClientId> = group.members.iter().copied().find(|m| {
            connections
                .get(m)
                .map(|c| c.name.eq_ignore_ascii_case(&intent.target_name))
                .unwrap_or(false)
        });
        let Some(target_cid) = target_cid else {
            // Had neither log nor reply: a misspelled /kick simply did
            // nothing, visibly or in server.log.
            tracing::debug!(
                leader = intent.leader,
                target = %intent.target_name,
                "GroupKick — no such member in the group"
            );
            handlers::send_refusal(
                &mut *server,
                leader_cid,
                &format!("{} isn't in your group.", intent.target_name),
            );
            continue;
        };
        if target_cid == leader_cid {
            // Reachable from the UI by typing your own name, unlike the
            // non-leader case, so it earns a reply.
            handlers::send_refusal(
                &mut *server,
                leader_cid,
                "Use /leave to leave your own group.",
            );
            continue;
        }
        let target_name = connections
            .get(&target_cid)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| intent.target_name.clone());
        super::looting::settle_turns(loot_bags, connections, group_manager, target_cid);
        if let Some((_gid, remaining, dissolved)) = group_manager.leave(target_cid) {
            tracing::info!(
                leader = intent.leader,
                kicked = target_cid,
                gid,
                remaining = remaining.len(),
                dissolved,
                "GroupKick processed"
            );
            // Notify the kicked member their group ended (from their POV).
            handlers::fan_group_ended(&mut *server, std::slice::from_ref(&target_cid), gid);
            handlers::send_system_line(
                &mut *server,
                leader_cid,
                &format!("{target_name} has been removed from the group."),
            );
            if dissolved {
                // Survivors (0 or 1) also need a dissolution notice.
                handlers::fan_group_ended(&mut *server, &remaining, gid);
            } else if let Some(member) = remaining.first() {
                mark_roster_stale(connections, *member);
            }
        }
    }

    // 4hbb. PD_W0014 — leader sets the group's loot distribution
    //       mode. Validate the sender is the leader and set the mode;
    //       every member sees it with the tick's roster
    //       (`refan_stale_rosters`), if it is another than it was.
    for intent in group_loot_mode_intents.drain(..) {
        let leader_cid = intent.leader as ClientId;
        let gid = match group_manager.group_of(leader_cid) {
            Some(g) if g.leader == leader_cid => g.id,
            _ => continue, // not grouped, or not the leader
        };
        let mode = groups::LootMode::from_u8(intent.mode);
        if let Some(g) = group_manager.groups.get_mut(&gid) {
            if g.loot_mode != mode {
                g.loot_mode = mode;
                mark_roster_stale(connections, leader_cid);
            }
        }
        handlers::send_system_line(
            &mut *server,
            leader_cid,
            &format!("Loot mode set to {}.", mode.name()),
        );
        tracing::info!(
            leader = intent.leader,
            gid,
            mode = intent.mode,
            "group loot mode set"
        );
    }

    // 4hbb-bis. PD_W0014 — a player toggled /autosplit. Fan a one-line
    //       notice to their group-mates (transparency: it changes
    //       whether the group shares coin from that member's loots).
    //       The toggler was told by the handler, so they're excluded
    //       here; a solo player has nobody else to tell.
    for intent in autosplit_notice_intents.drain(..) {
        let toggler_cid = intent.char_id as ClientId;
        let gid = match group_manager.group_of(toggler_cid) {
            Some(g) => g.id,
            None => continue, // solo → nobody to notify
        };
        let toggler_name = connections
            .get(&toggler_cid)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| "Someone".to_string());
        let text = format!(
            "{} set auto-split {}.",
            toggler_name,
            if intent.on { "on" } else { "off" }
        );
        let members: Vec<ClientId> = match group_manager.groups.get(&gid) {
            Some(g) => g.members.clone(),
            None => continue,
        };
        for member_cid in members {
            if member_cid == toggler_cid {
                continue; // the handler told the toggler
            }
            if connections.get(&member_cid).is_some_and(|c| c.in_world) {
                handlers::send_group_notice(&mut *server, member_cid, text.clone());
            }
        }
    }

    // 4hbc. PD_W0014 — leader hands leadership to a member. Validate
    //       (current leader → existing member); both old and new leader
    //       see the change with the tick's roster. Fixes the
    //       launcher-mode gap where pass-leadership was local-only.
    for intent in group_pass_leadership_intents.drain(..) {
        if intent.leader == intent.new_leader {
            continue; // forged: the game offers it for the others only
        }
        if let Some(gid) =
            group_manager.pass_leadership(intent.leader as ClientId, intent.new_leader as ClientId)
        {
            tracing::info!(
                leader = intent.leader,
                to = intent.new_leader,
                gid,
                "group leadership passed"
            );
            mark_roster_stale(connections, intent.leader as ClientId);
        }
    }
}

/// Has the roster of `member`'s group sent to it again this tick.
fn mark_roster_stale(connections: &mut HashMap<ClientId, PerConnection>, member: ClientId) {
    if let Some(conn) = connections.get_mut(&member) {
        conn.group_roster_stale = true;
    }
}

/// Re-send the roster of every group with a member whose roster went stale
/// this tick (`PerConnection::group_roster_stale`): a level moved
/// (`progression::award_xp`), so group-mates see a level-up, or a death's
/// de-level, at once (PD_W0031); somebody joined, left or was removed; or the
/// leader changed the loot mode or passed the lead on. One roster per group
/// however often any of it happened: a leader who set the mode a few hundred
/// times in one packet cut the whole group off (until 2026-12-31), and so did
/// a dozen who joined and left in every tick.
pub(super) fn refan_stale_rosters(world: &mut WorldState) {
    let WorldState {
        server,
        connections,
        group_manager,
        ..
    } = world;
    let mut stale: Vec<groups::GroupId> = Vec::new();
    for (cid, conn) in connections.iter_mut() {
        if !std::mem::take(&mut conn.group_roster_stale) {
            continue;
        }
        if let Some(g) = group_manager.group_of(*cid) {
            if !stale.contains(&g.id) {
                stale.push(g.id);
            }
        }
    }
    for gid in stale {
        handlers::fan_current_roster(&mut *server, connections, group_manager, gid);
    }
}
