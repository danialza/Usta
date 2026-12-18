import SwiftUI
import UstaProto
import UserNotifications

extension Usta_V1_Role {
    /// What has to be there before this role can begin. The one who writes the
    /// plan opens the project: QA's report comes back to them, but waiting for
    /// it first would leave the whole team waiting in a circle.
    var waitsFor: [String] {
        handoffPublishes.contains("kickoff.plan.ready") ? [] : handoffSubscribes
    }
}

/// Live workspace state derived from event bus + roles. Single source of truth
/// for "which role is ready, working, or done" — used by AssistantsGrid (step
/// badge color) and ActivityFeed (next-ready banner, fan-out hints).
@MainActor
final class WorkspaceBus: ObservableObject {
    /// Messages between this project's views. See ProjectState.
    let notes = NotificationCenter()
    /// What the project's files want to run and the user has not allowed yet.
    @Published var review: [Usta_V1_TeamReviewItem] = []
    /// A ready-made team picked before the project was opened.
    @Published var offeredTeam: String? = nil
    @Published var events: [Usta_V1_Event] = []
    @Published var roles: [Usta_V1_Role] = []
    /// Event ids newly observed since last poll (UI highlights them).
    @Published var freshIds: Set<Int64> = []
    /// Sticky bottleneck pick recomputed by `refresh()`. Used by Next-Action
    /// bar to stop flickering between equal-scored candidates each poll.
    @Published var pinnedBottleneckName: String? = nil
    /// After OrchestrateFeature, the plan's role names in order. Boosts
    /// these roles to the top of ordering until they go .done again.
    @Published var orchestrationOrder: [String] = []
    /// Roles we've already fired auto-regen for (per readiness transition).
    /// Cleared when role leaves .ready/.bottleneck state. Stops the 429 storm
    /// from broadcasting regen every 1.2s poll.
    private var autoRegenFired: Set<String> = []
    /// Cooldown: per-role earliest time we may fire another auto-regen.
    private var autoRegenCooldown: [String: Date] = [:]
    /// In-window toast queue (auto-clears after a few seconds).
    @Published var toasts: [ToastItem] = []
    /// Last set of "ready" role names — used to detect changes.
    private var lastReady: Set<String> = []
    /// Have we asked for notification permission?
    private var notifAuthRequested = false

    struct ToastItem: Identifiable, Equatable {
        let id = UUID()
        let kind: Kind
        let title: String
        let body: String
        enum Kind { case regen, ready, info }
    }

    func toast(kind: ToastItem.Kind, title: String, body: String) {
        let t = ToastItem(kind: kind, title: title, body: body)
        toasts.append(t)
        let tid = t.id
        Task { [weak self] in
            try? await Task.sleep(nanoseconds: 5_500_000_000)
            self?.toasts.removeAll { $0.id == tid }
        }
        // Also post as system notification (silent if user hasn't granted).
        ensureNotifAuth()
        let content = UNMutableNotificationContent()
        content.title = title
        content.body = body
        content.sound = nil
        let req = UNNotificationRequest(identifier: tid.uuidString, content: content, trigger: nil)
        UNUserNotificationCenter.current().add(req, withCompletionHandler: nil)
    }

    private func ensureNotifAuth() {
        if notifAuthRequested { return }
        notifAuthRequested = true
        UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .badge]) { _, _ in }
    }

    enum RoleState: String { case pending, ready, working, done }

    /// Names of roles that have received a kickoff but haven't fully published
    /// yet — UI calls `markWorking(name)` on Send and the bus auto-clears
    /// once the role becomes .done.
    @Published var working: Set<String> = []

    func markWorking(_ name: String) { working.insert(name) }

    /// Topics that should reopen done roles: explicit feature request,
    /// failing tests, security findings, deploy rollbacks, blocked items.
    static func isBlockerTopic(_ topic: String) -> Bool {
        if topic == "feature.requested" { return true }
        let t = topic.lowercased()
        let suffixes = [".failing", ".failed", ".finding", ".rejected",
                        ".rolled_back", ".broken", ".blocked"]
        return suffixes.contains(where: { t.hasSuffix($0) })
    }

    /// Loose topic match — `tests.passing` satisfies `qa.tests.passing` and
    /// vice-versa. Tolerates PM-side prefix mistakes so orchestration
    /// doesn't deadlock on naming drift.
    private static func topicMatches(_ wanted: String, in published: Set<String>) -> Bool {
        if published.contains(wanted) { return true }
        let suffix = wanted.split(separator: ".").last.map(String.init) ?? wanted
        for p in published {
            if p == wanted { return true }
            if p == suffix { return true }
            if p.hasSuffix("." + wanted) { return true }
            if wanted.hasSuffix("." + p) { return true }
            // last two segments must match (allow `ui.page.created` ~ `page.created`)
            let last2 = wanted.split(separator: ".").suffix(2).joined(separator: ".")
            if !last2.isEmpty && (p.hasSuffix(last2) || p == last2) { return true }
        }
        return false
    }

    /// Role lifecycle inferred from event log + working set.
    /// - .working if user fired its kickoff but it hasn't published all yet
    /// - .done if role published every topic in its `handoffPublishes` set
    /// - .ready if every subscribed topic has been published by SOMEONE
    /// - .pending otherwise
    // O(1) state cache. Without this, AssistantsGrid + role-chip strip +
    // ActivityFeed each call state(of:) per role per render — 50+ calls
    // per UI frame, each O(events). That was the chip-switch lag source.
    private struct StateCache {
        var stamp: Int = -1                 // hash of (events, roles, working)
        var states: [String: RoleState] = [:]
    }
    private var stateCache = StateCache()

    func state(of name: String) -> RoleState {
        ensureStateCache()
        return stateCache.states[name] ?? .pending
    }

    private func ensureStateCache() {
        // Cheap stamp: combine sizes + first/last ids. Skip work if same.
        let stamp = events.count &+ (events.last?.id.hashValue ?? 0) &+ roles.count &+ working.count
        if stamp == stateCache.stamp { return }
        stateCache.stamp = stamp

        let latestFeatureMs = events
            .filter { Self.isBlockerTopic($0.topic) }
            .map { $0.createdUnixMs }
            .max() ?? 0
        let allTopics = Set(events.map { $0.topic })

        // mineRecent per role in one pass over events
        var mineByRole: [String: Set<String>] = [:]
        for ev in events where ev.createdUnixMs > latestFeatureMs {
            mineByRole[ev.fromRole, default: []].insert(ev.topic)
        }

        var out: [String: RoleState] = [:]
        for r in roles {
            let mine = mineByRole[r.name] ?? []
            let pubsDone = !r.handoffPublishes.isEmpty
                && r.handoffPublishes.contains { Self.topicMatches($0, in: mine) }
            if pubsDone { out[r.name] = .done; continue }
            if working.contains(r.name) { out[r.name] = .working; continue }
            let subsMet = r.waitsFor.isEmpty
                || r.waitsFor.allSatisfy { Self.topicMatches($0, in: allTopics) }
            out[r.name] = subsMet ? .ready : .pending
        }
        stateCache.states = out
    }

    /// Group key for a role: prefix of first published topic
    /// (e.g. "ui.component.added" → "ui", "api.contract.defined" → "api").
    /// Roles in the same group are likely to touch overlapping code areas.
    func group(of name: String) -> String? {
        guard let r = roles.first(where: { $0.name == name }) else { return nil }
        let topics = r.handoffPublishes + r.handoffSubscribes
        return topics.first?.split(separator: ".").first.map(String.init)
    }

    /// Roles currently working that share a group with `candidate`.
    func conflicts(with candidate: String) -> [String] {
        guard let g = group(of: candidate) else { return [] }
        return working
            .filter { $0 != candidate && group(of: $0) == g }
            .sorted()
    }

    /// For a pending role, list its missing-upstream topics + which role
    /// would publish each. Used by the UI to explain "blocked on …".
    /// Single canonical priority used by chip strip, grid, step badge.
    /// Lower = higher visual priority (do this first).
    /// working(0) > ready(1) > bottleneck-pending(2) > pending(3) > done(4)
    func priority(of name: String) -> Int {
        let s = state(of: name)
        // Roles in the current OrchestrateFeature plan get top priority
        // until they go .done — keeps the plan visible while running.
        let isOrchestrated = orchestrationOrder.contains(name)
        switch s {
        case .working: return isOrchestrated ? 0 : 1
        case .ready:   return isOrchestrated ? 2 : 3
        case .pending:
            // Pinned bottleneck = "do this NOW to unblock everyone else".
            // Beats orchestrated-pending so the bar's recommendation lines
            // up with pane #1 in the grid.
            if name == pinnedBottleneckName { return 2 }
            return isOrchestrated ? 4 : 6
        case .done:    return 7
        }
    }

    /// Stable ordering for all role-list UI. Sorts by priority, tie-breaks
    /// by topological tier (upstream first), then alphabetic.
    func orderedRoles(_ all: [Usta_V1_Role]) -> [Usta_V1_Role] {
        // Cheap topo tier — same algo as AssistantsGrid stepFor but reusable.
        var producers: [String: Set<String>] = [:]
        for r in all { for t in r.handoffPublishes { producers[t, default: []].insert(r.name) } }
        var tier: [String: Int] = [:]
        var remaining = all
        var t = 1
        while !remaining.isEmpty {
            let ready = remaining.filter { r in
                r.waitsFor.allSatisfy { topic in
                    (producers[topic] ?? []).allSatisfy { p in p == r.name || tier[p] != nil }
                }
            }
            if ready.isEmpty { for r in remaining { tier[r.name] = t }; break }
            for r in ready { tier[r.name] = t }
            let done = Set(ready.map { $0.name })
            remaining.removeAll { done.contains($0.name) }
            t += 1
        }
        return all.sorted { a, b in
            let pa = priority(of: a.name), pb = priority(of: b.name)
            if pa != pb { return pa < pb }
            let ta = tier[a.name] ?? 99, tb = tier[b.name] ?? 99
            if ta != tb { return ta < tb }
            return a.name < b.name
        }
    }

    /// Pending role that's blocking the most others. Count how many pending
    /// roles transitively wait on each pending role's outputs; pick the max.
    /// Used when the bus is deadlocked — UI tells user where to type.
    func bottleneck() -> (name: String, dependents: Int, cycle: Bool)? {
        // First: if ANY role is ready (no missing upstream) but hasn't acted,
        // suggest that role instead of pretending there's a cycle. This is
        // the natural project starter — e.g. product-manager with no
        // internal subscribes when the team has just been scaffolded.
        // "Effectively ready" = a role whose every unmet upstream sub has NO
        // producer in this team (orphan). Orphan subs are dead deps —
        // hallucinated by the PM yaml generator — and shouldn't block start.
        let publishedSet = Set(events.map { $0.topic })
        let pendingNames = Set(roles.filter { state(of: $0.name) == .pending }.map { $0.name })
        func subSatisfied(_ sub: String) -> Bool {
            // Exact / loose match against published
            if publishedSet.contains(sub) { return true }
            if publishedSet.contains(where: {
                $0.hasSuffix("." + sub) || sub.hasSuffix("." + $0) || $0 == sub
            }) { return true }
            return false
        }
        func hasProducer(_ sub: String) -> Bool {
            roles.contains { other in
                other.handoffPublishes.contains { p in
                    p == sub || p.hasSuffix("." + sub) || sub.hasSuffix("." + p)
                }
            }
        }
        func effectivelyReady(_ r: Usta_V1_Role) -> Bool {
            if working.contains(r.name) { return false }
            // Already published any of its declared topics since the last
            // blocker → role is done, not a fresh starter
            let latestBlockerMs = events.filter { Self.isBlockerTopic($0.topic) }
                .map { $0.createdUnixMs }.max() ?? 0
            let mineRecent = Set(events
                .filter { $0.fromRole == r.name && $0.createdUnixMs > latestBlockerMs }
                .map { $0.topic })
            if !r.handoffPublishes.isEmpty,
               r.handoffPublishes.contains(where: { mineRecent.contains($0) }) {
                return false
            }
            for sub in r.waitsFor {
                if subSatisfied(sub) { continue }
                if hasProducer(sub) { return false }   // real upstream still pending
                // orphan sub → ignore
            }
            return true
        }
        func plainScore(_ r: Usta_V1_Role) -> Int {
            let pubs = Set(r.handoffPublishes)
            return roles.filter { pendingNames.contains($0.name) }
                .reduce(0) { n, p in
                    n + (p.waitsFor.contains(where: { pubs.contains($0) }) ? 1 : 0)
                }
        }
        let starterPool = roles.filter { effectivelyReady($0) }
            .sorted { a, b in
                let sa = plainScore(a), sb = plainScore(b)
                if sa != sb { return sa > sb }
                return a.name < b.name
            }
        if let starter = starterPool.first {
            return (starter.name, plainScore(starter), false)
        }
        // No effectively-ready role → real cycle. If PM orchestrated a plan
        // (kickoff.plan.ready), pick the first still-pending role from that
        // plan over the "blocks most" heuristic. PM's plan = ground truth.
        if !orchestrationOrder.isEmpty {
            let pendingNames2 = Set(roles.filter { state(of: $0.name) == .pending }.map { $0.name })
            if let firstPlanned = orchestrationOrder.first(where: { pendingNames2.contains($0) }) {
                let pubs = Set(roles.first(where: { $0.name == firstPlanned })?.handoffPublishes ?? [])
                let deps = roles.filter { pendingNames2.contains($0.name) }
                    .reduce(0) { n, p in
                        n + (p.waitsFor.contains(where: { pubs.contains($0) }) ? 1 : 0)
                    }
                return (firstPlanned, deps, false)
            }
        }
        let pending = roles.filter { state(of: $0.name) == .pending }
        if pending.isEmpty { return nil }
        // For each pending role X, count how many OTHER pending roles
        // subscribe to a topic X publishes.
        var score: [String: Int] = [:]
        for x in pending {
            let xPubs = Set(x.handoffPublishes)
            var n = 0
            for other in pending where other.name != x.name {
                for s in other.waitsFor {
                    if xPubs.contains(s)
                        || xPubs.contains(where: { Self.topicMatches(s, in: [$0]) }) {
                        n += 1
                        break
                    }
                }
            }
            score[x.name] = n
        }
        // Cycle? A cycle exists if for some pending X, X also waits on
        // something Y publishes where Y waits on X. Quick heuristic: every
        // pending role is downstream of at least one other pending role.
        let allDownstream = pending.allSatisfy { p in
            let miss = missingFor(p.name).map { $0.from }
            return miss.contains(where: { from in pending.contains { $0.name == from } })
        }
        // Deterministic tie-break: higher score first, then alphabetic name asc.
        // Without this, swift Dictionary iteration order changes between polls
        // and the bar flickers between equal-scored candidates.
        let ranked = score.sorted { a, b in
            if a.value != b.value { return a.value > b.value }
            return a.key < b.key
        }
        let best = ranked.first ?? (key: pending[0].name, value: 0)
        return (best.key, best.value, allDownstream)
    }

    /// Topics this role still owes (in handoffPublishes but not yet
    /// republished SINCE the most recent feature.requested event). Used by
    /// "Mark done" to know what to backfill.
    func unpublishedFor(_ name: String) -> [String] {
        guard let r = roles.first(where: { $0.name == name }) else { return [] }
        let latestFeatureMs = events
            .filter { Self.isBlockerTopic($0.topic) }
            .map { $0.createdUnixMs }
            .max() ?? 0
        let mine = Set(events
            .filter { $0.fromRole == name && $0.createdUnixMs > latestFeatureMs }
            .map { $0.topic })
        return r.handoffPublishes.filter { topic in
            !Self.topicMatches(topic, in: mine)
        }
    }

    func missingFor(_ name: String) -> [(topic: String, from: String)] {
        guard let r = roles.first(where: { $0.name == name }) else { return [] }
        let published = Set(events.map { $0.topic })
        return r.waitsFor
            .filter { !Self.topicMatches($0, in: published) }
            .map { topic in
                // Find producer with fuzzy match too.
                let pub = roles.first(where: { r in
                    r.handoffPublishes.contains(where: { Self.topicMatches(topic, in: [$0]) })
                })?.name ?? "?"
                return (topic, pub)
            }
    }

    /// Roles currently ready to act (have all upstream events) but not done.
    /// Sorted by canonical priority (orchestration-boosted first, then topo).
    var readyNow: [String] {
        let names = roles.map { $0.name }.filter { state(of: $0) == .ready }
        // Order by orchestrationOrder index first (if present), then by
        // orderedRoles which respects topo tiers.
        let ordered = orderedRoles(roles).map { $0.name }
        return names.sorted { a, b in
            let ia = orchestrationOrder.firstIndex(of: a) ?? Int.max
            let ib = orchestrationOrder.firstIndex(of: b) ?? Int.max
            if ia != ib { return ia < ib }
            let pa = ordered.firstIndex(of: a) ?? Int.max
            let pb = ordered.firstIndex(of: b) ?? Int.max
            return pa < pb
        }
    }

    /// For an event, which roles subscribe to its topic (auto-dispatch targets).
    func subscribers(of topic: String) -> [String] {
        roles
            .filter { $0.handoffSubscribes.contains(topic) }
            .map { $0.name }
    }

    private var pollTask: Task<Void, Never>? = nil
    private weak var client: UstaClientModel?

    func start(workspaceID: String, client: UstaClientModel, roles: [Usta_V1_Role]) {
        self.client = client
        self.roles = roles
        pollTask?.cancel()
        pollTask = Task { [weak self] in
            await self?.refresh(workspaceID: workspaceID)
            while !Task.isCancelled {
                // 4s instead of 1.2s — UI doesn't need event log updates
                // every second; the cost was a full SwiftUI tree
                // invalidation 50 times/minute.
                try? await Task.sleep(nanoseconds: 4_000_000_000)
                if Task.isCancelled { break }
                await self?.refresh(workspaceID: workspaceID)
            }
        }
    }

    func stop() { pollTask?.cancel(); pollTask = nil }

    /// False once the user has left the project: no pane is there to act.
    var isOnScreen: Bool { pollTask != nil }

    func loadReview(workspaceID: String, client: UstaClientModel) async {
        if let items = await client.reviewTeam(workspaceID: workspaceID), items != review {
            review = items
        }
    }

    func updateRoles(_ rs: [Usta_V1_Role]) { self.roles = rs }

    /// Trigger an immediate refresh outside the poll cadence (Refresh button).
    func refreshNow(workspaceID: String) {
        Task { await self.refresh(workspaceID: workspaceID) }
    }

    // MARK: - Cross-vendor review

    /// Event ids we've already queued a review for (session-scoped dedup).
    private var crossReviewedIds: Set<Int64> = []

    /// CLI vendor family for a role ("claude" / "codex" / "gemini" / "aider").
    private func vendor(of role: Usta_V1_Role) -> String {
        let cmd = role.cliCommand.trimmingCharacters(in: .whitespaces)
        if cmd.isEmpty { return "claude" }
        return String(cmd.split(separator: " ").first ?? "claude")
    }

    /// When a role finishes something (topic *.ready) and the workspace has
    /// cross-review enabled, prep a review kickoff in a DIFFERENT-vendor
    /// role's pane (Claude writes → Codex critiques). Never auto-sends —
    /// the prompt appears in the reviewer's kickoff banner for the user.
    private func maybeQueueCrossReview(for ev: Usta_V1_Event, workspaceID: String) {
        guard UserDefaults.standard.bool(forKey: "usta.crossreview.\(workspaceID)") else { return }
        guard ev.topic.hasSuffix(".ready"), ev.topic != "kickoff.plan.ready" else { return }
        guard !crossReviewedIds.contains(ev.id) else { return }
        guard let publisher = roles.first(where: { $0.name == ev.fromRole }) else { return }
        let pubVendor = vendor(of: publisher)
        let candidates = roles.filter { $0.name != ev.fromRole && vendor(of: $0) != pubVendor }
        guard !candidates.isEmpty else { return }
        // Prefer natural reviewer roles, else any different-vendor role.
        let reviewer = candidates.first {
            let n = $0.name.lowercased()
            return n.contains("qa") || n.contains("review") || n.contains("security")
        } ?? candidates[0]
        crossReviewedIds.insert(ev.id)
        let prompt = """
        Cross-review: @\(ev.fromRole) just published `\(ev.topic)` — "\(ev.summary)". \
        You run a different AI vendor, so review their work with fresh eyes. \
        Inspect the recent changes (git diff / files listed in the event), check \
        correctness, edge cases, and security. Write findings to \
        /docs/REVIEW-\(ev.topic.replacingOccurrences(of: ".", with: "-")).md. \
        Publish issue.reported for each concrete defect (one line each), or state LGTM if clean.
        """
        notes.post(
            name: .ustaCrossReview,
            object: nil,
            userInfo: ["role": reviewer.name, "prompt": prompt]
        )
        toast(kind: .info,
              title: "Cross-review queued",
              body: "@\(reviewer.name) (\(vendor(of: reviewer))) will review @\(ev.fromRole)'s \(ev.topic) — prompt ready in its pane")
    }

    private func shouldAutoRegen(_ name: String) -> Bool {
        if autoRegenFired.contains(name) { return false }
        if let until = autoRegenCooldown[name], until > Date() { return false }
        return true
    }

    private func markAutoRegenFired(_ name: String) {
        autoRegenFired.insert(name)
        autoRegenCooldown[name] = Date().addingTimeInterval(60)
    }

    /// Drop all dedup so freshly-opened features can fire auto-regen even
    /// for roles previously marked done. Called after OrchestrateFeature.
    func resetAutoRegenGuards() {
        autoRegenFired.removeAll()
        autoRegenCooldown.removeAll()
        lastReady.removeAll()  // force a "newly ready" delta on next refresh
        pinnedBottleneckName = nil
    }

    /// Remember plan order so UI can boost those roles to the top.
    func setOrchestrationOrder(_ names: [String]) {
        orchestrationOrder = names
    }

    private func refresh(workspaceID: String) async {
        guard let client else { return }
        let fresh = await client.listEvents(workspaceID: workspaceID, limit: 200)
        let oldIds = Set(events.map { $0.id })
        let allFreshIds = Set(fresh.map { $0.id })
        let newIds = allFreshIds.subtracting(oldIds)
        // Short-circuit: if NO ids changed (no new events, no removals),
        // skip the @Published assignment. Otherwise every poll invalidates
        // the entire SwiftUI tree even when nothing happened on the bus.
        if oldIds == allFreshIds {
            return
        }
        events = fresh.sorted(by: { $0.id < $1.id })
        // Recover orchestration order from the most recent kickoff.plan.ready
        // event so the bottleneck picker has a truth-source even when nobody
        // clicked OrchestrateFeature in this session (scaffold auto-fires it
        // server-side). Parse role-name mentions in order of appearance.
        if orchestrationOrder.isEmpty,
           let plan = events.reversed().first(where: { $0.topic == "kickoff.plan.ready" }) {
            let txt = plan.summary.lowercased()
            var found: [(name: String, pos: Int)] = []
            for r in roles {
                let needles = [
                    r.name.lowercased(),
                    r.name.lowercased().replacingOccurrences(of: "-", with: " "),
                    "@\(r.name.lowercased())",
                ]
                for n in needles {
                    if let pos = txt.range(of: n)?.lowerBound {
                        found.append((r.name, txt.distance(from: txt.startIndex, to: pos)))
                        break
                    }
                }
            }
            let ordered = found.sorted { $0.pos < $1.pos }.map { $0.name }
            if !ordered.isEmpty { orchestrationOrder = ordered }
        }
        if !newIds.isEmpty {
            freshIds = newIds
            // Notify subscriber roles about each new event so their panes
            // can auto-regenerate their next-task kickoff.
            let newEvents = fresh.filter { newIds.contains($0.id) }
            var triggered: Set<String> = []
            for ev in newEvents {
                for r in roles where r.handoffSubscribes.contains(ev.topic) && r.name != ev.fromRole {
                    notes.post(name: .ustaEventForRole, object: r.name)
                    triggered.insert(r.name)
                }
                maybeQueueCrossReview(for: ev, workspaceID: workspaceID)
            }
            if !triggered.isEmpty {
                let names = triggered.sorted().map { "@\($0)" }.joined(separator: ", ")
                toast(kind: .regen,
                      title: "System updated next task",
                      body: "Regenerating for \(names) based on new events")
            }
            let toClear = newIds
            Task { [weak self] in
                try? await Task.sleep(nanoseconds: 6_000_000_000)
                self?.freshIds.subtract(toClear)
            }
        }
        // Ready-set change detector → "Next: @a, @b"
        let nowReady = Set(readyNow)
        let newlyReady = nowReady.subtracting(lastReady)
        if !newlyReady.isEmpty && !lastReady.isEmpty {
            // Skip on first tick (when lastReady is empty) to avoid spam at boot.
            let body = newlyReady.sorted().map { "@\($0)" }.joined(separator: ", ")
            toast(kind: .ready, title: "Ready to start", body: "Next: \(body)")
        }
        lastReady = nowReady
        // Drop "working" flag once role has published all its outputs.
        let stillWorking = working.filter { name in
            guard let r = roles.first(where: { $0.name == name }) else { return false }
            let mine = Set(events.filter { $0.fromRole == name }.map { $0.topic })
            let pubs = Set(r.handoffPublishes)
            return !(pubs.isSubset(of: mine) && !pubs.isEmpty)
        }
        if stillWorking != working { working = stillWorking }
        // Drop orchestrationOrder when every plan role is .done so the boost
        // goes away once the team finishes the feature.
        if !orchestrationOrder.isEmpty &&
           orchestrationOrder.allSatisfy({ state(of: $0) == .done }) {
            orchestrationOrder.removeAll()
        }
        // Recompute sticky bottleneck. Keep the current pin if it's still a
        // valid pending role; only switch when the existing pick goes away.
        let bn = bottleneck()
        if let current = pinnedBottleneckName,
           roles.contains(where: { $0.name == current && state(of: current) == .pending }) {
            // pin is still valid — keep it
        } else {
            let next = bn?.name
            if next != pinnedBottleneckName {
                pinnedBottleneckName = next
                if let n = next, shouldAutoRegen(n) {
                    notes.post(name: .ustaAutoRegenerate, object: n)
                    markAutoRegenFired(n)
                }
            }
        }
        // Only fire auto-regen for roles that JUST became ready since last
        // poll. Avoids 429-bombing anthropic with N parallel regens every
        // 1.2s tick. Per-role 60s cooldown on top.
        for name in newlyReady where shouldAutoRegen(name) {
            notes.post(name: .ustaAutoRegenerate, object: name)
            markAutoRegenFired(name)
        }
        // Drop fired flag for roles that left ready/bottleneck so a future
        // re-entry retriggers regen.
        autoRegenFired = autoRegenFired.filter { name in
            let s = state(of: name)
            return s == .ready || (s == .pending && name == pinnedBottleneckName)
        }
    }
}
