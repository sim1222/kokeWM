// SPDX-License-Identifier: GPL-3.0-or-later
using System.Collections.Immutable;

namespace Koke.Policy.Host;

/// <summary>
/// What the markers say (m3-plan 3.29, A16): the generation that runs (by its source's hash, or
/// <see cref="Generation.Builtin"/>), the one on trial, the source not trusted yet that compiles,
/// the last good one, the hashes put aside, and how many times the host ended without kokeWM
/// closing the session while each one ran or compiled.
/// </summary>
sealed record MarkerState
{
    public string? Running { get; init; }
    public string? Pending { get; init; }
    public string? Compiling { get; init; }
    public string? LastGood { get; init; }
    public ImmutableHashSet<string> Quarantined { get; init; } = [];
    public ImmutableDictionary<string, int> Crashes { get; init; } = ImmutableDictionary<string, int>.Empty;
}

/// <summary>
/// How the markers change (m3-plan 3.29, A16; the table is ADR-023's). A source is tried before
/// it is trusted: from before it compiles until the compile ends, its compile is on trial (a host
/// that ends meanwhile counts the end against that source, not against the generation that runs);
/// it is pending from before it is built into a generation until it has run 10 seconds and
/// answered a request, and then it is the last good one. The running marker is
/// written at every start and names the generation that runs; only a session kokeWM closed (or
/// the host's own restart) clears it, so that a start that finds it knows the last run ended
/// some other way: a crash, a stack overflow, <c>Environment.Exit</c>, a kill.
/// </summary>
static class MarkerRules
{
    /// <summary>The ends with the running marker left after which a hash is put aside.</summary>
    public const int CrashesToQuarantine = 3;

    /// <summary>
    /// The host starts. After a run that ended badly, the pending source is put aside if there
    /// was one (it was on trial); a source that compiled counts the end, and is put aside at the
    /// third (J-5789: not the generation that ran, the last good one that is innocent of it),
    /// unless it is the last good one, whose compile counts nothing (CX3-8, as J-5860: the last
    /// good one is not put aside for its compiles; the supervisor's limit bounds a copy that
    /// kills every compile); with neither, the running one counts the end, and is put aside at
    /// the third (the last good one too: then there is none). After a run that ended well, a
    /// pending source is not put aside: it is tried again, as the source it is. Either way
    /// nothing is pending or compiling any more, and the built-in policy runs until another
    /// generation does.
    /// </summary>
    public static MarkerState Started(MarkerState s)
    {
        if (s.Running is { } running)
        {
            var pending = s.Pending;
            var lastGood = s.LastGood;
            if (pending is not null) s = Quarantine(s, pending);
            if (s.Compiling is { } compiling)
            {
                if (compiling != lastGood) s = Crashed(s, compiling);
            }
            else if (pending is null && running != Generation.Builtin)
            {
                s = Crashed(s, running);
            }
        }
        return s with { Pending = null, Compiling = null, Running = Generation.Builtin };
    }

    /// <summary>
    /// The host's sources are known (J-5859): the crash counts of every other hash are dropped.
    /// A count is removed only when its source is promoted or put aside, so a source that ended
    /// a host once and is never compiled again would keep its line for good.
    /// </summary>
    public static MarkerState CrashesKept(MarkerState s, IReadOnlyCollection<string> sources) =>
        s with { Crashes = s.Crashes.RemoveRange(s.Crashes.Keys.Where(hash => !sources.Contains(hash))) };

    /// <summary>A source is about to be built into a generation that is not trusted yet.</summary>
    public static MarkerState TrialBegun(MarkerState s, string hash) => s with { Pending = hash };

    /// <summary>A source is about to compile.</summary>
    public static MarkerState CompileBegun(MarkerState s, string hash) => s with { Compiling = hash };

    /// <summary>The compile of <paramref name="hash"/> ended (built or not): the host lived through it.</summary>
    public static MarkerState CompileEnded(MarkerState s, string hash) => s.Compiling == hash ? s with { Compiling = null } : s;

    /// <summary>
    /// The generation of <paramref name="hash"/> runs. A trusted one (the last good one, the
    /// built-in) ends any trial: the generation on trial was let go.
    /// </summary>
    public static MarkerState Activated(MarkerState s, string hash, bool trusted) =>
        s with { Running = hash, Pending = trusted ? null : s.Pending };

    /// <summary>
    /// The source about to be tried did not become a generation (its entry threw, say): pending
    /// is again the generation still on trial, <paramref name="stillOnTrial"/>, if one is (C5-04).
    /// </summary>
    public static MarkerState TrialAbandoned(MarkerState s, string? stillOnTrial) => s with { Pending = stillOnTrial };

    /// <summary>
    /// The source of <paramref name="hash"/> failed its trial (its generation threw on every call,
    /// or it took the host past its memory limit, whether it started or not): it is put aside, and
    /// pending is again the generation still on trial, <paramref name="stillOnTrial"/>, if one is.
    /// </summary>
    public static MarkerState TrialFailed(MarkerState s, string hash, string? stillOnTrial = null) =>
        Quarantine(s, hash) with { Pending = stillOnTrial == hash ? null : stillOnTrial };

    /// <summary>
    /// The generation of <paramref name="hash"/> has run long enough: its source is the last good
    /// one, and put aside no more, if it was (the user had it tried again: issue #65).
    /// </summary>
    public static MarkerState Promoted(MarkerState s, string hash) => s with
    {
        LastGood = hash,
        Pending = s.Pending == hash ? null : s.Pending,
        Quarantined = s.Quarantined.Remove(hash),
        Crashes = s.Crashes.Remove(hash),
    };

    /// <summary>kokeWM closed the session (or the host restarts itself): the run ended well, a compile in it too.</summary>
    public static MarkerState EndedWell(MarkerState s) =>
        s with { Running = null, Compiling = null, Crashes = s.Running is { } running ? s.Crashes.Remove(running) : s.Crashes };

    /// <summary>
    /// A call of the generation of <paramref name="hash"/> hung (the watchdog caught it, and the
    /// host ends at once): its source is put aside, and the run is judged, so the next start
    /// judges nothing more of it.
    /// </summary>
    public static MarkerState Hung(MarkerState s, string hash) => Quarantine(s, hash) with { Running = null, Pending = null, Compiling = null };

    // A bad end counted against `hash`, which is put aside at the CrashesToQuarantine-th (unless it is already).
    static MarkerState Crashed(MarkerState s, string hash)
    {
        if (s.Quarantined.Contains(hash)) return s;
        int crashes = s.Crashes.GetValueOrDefault(hash) + 1;
        return crashes >= CrashesToQuarantine ? Quarantine(s, hash) : s with { Crashes = s.Crashes.SetItem(hash, crashes) };
    }

    static MarkerState Quarantine(MarkerState s, string hash) => s with
    {
        Quarantined = s.Quarantined.Add(hash),
        Crashes = s.Crashes.Remove(hash),
        LastGood = s.LastGood == hash ? null : s.LastGood,
    };
}

/// <summary>
/// A promotion on its way to the disk (<see cref="PolicyMarkers.BeginPromotion"/>). Until the
/// markers name its source the last good one, it can still be called off
/// (<see cref="PolicyMarkers.Settle"/>).
/// </summary>
sealed class Promotion
{
    /// <summary>Where it stands; changed and read under the markers' lock, but once <see cref="Writing"/> completed.</summary>
    internal enum Outcome { Underway, Made, CalledOff }

    internal Outcome Stands { get; set; }

    /// <summary>Completes once nothing of it is written any more; faulted when the disk refused it.</summary>
    public Task Writing { get; internal set; } = Task.CompletedTask;
}

/// <summary>
/// The markers in a private directory (<c>KOKE_POLICY_STATE</c>, m3-plan 3.29): each change of
/// <see cref="MarkerRules"/> is on the disk before the call returns (<see cref="MarkerFile"/>),
/// so that a crash right after it still finds it. A hang and SIGTERM or SIGHUP make the last
/// change of a host's life (<see cref="Hang"/>, <see cref="Terminated"/>); a hang still follows
/// a signal's change. The last good source is kept as a copy, from which it is compiled again
/// when the cache does not hold it (m3-plan 3.31).
/// </summary>
sealed class PolicyMarkers
{
    readonly string _dir;
    // Writes a text into a path durably.
    readonly Action<string, string> _write;
    // The session's thread changes the markers, a promotion's does too, and the watchdog's and the
    // signal's make the last change.
    readonly Lock _lock = new();
    // One promotion at a time writes the last good source's copy and removes the others'. Taken
    // before _lock, and never by the session's thread.
    readonly Lock _copies = new();
    End _end;

    // The last change made so far, if one was.
    enum End { None, Signal, Hang }

    PolicyMarkers(string dir, MarkerState state, Action<string, string> write)
    {
        _dir = dir;
        _write = write;
        State = state;
    }

    /// <summary>What the markers say now.</summary>
    public MarkerState State { get; private set; }

    /// <summary>
    /// The markers in <paramref name="dir"/>, once the start's rule applied (<see cref="MarkerRules.Started"/>),
    /// written by <paramref name="write"/> (<see cref="MarkerFile.WriteDurably"/> by default).
    /// </summary>
    /// <exception cref="UnsafeDirectoryException">The directory is not private.</exception>
    /// <exception cref="IOException">The markers cannot be read or written.</exception>
    public static PolicyMarkers Open(string dir, Action<string, string>? write = null)
    {
        PrivateDirectory.Ensure(dir);
        var markers = new PolicyMarkers(dir, MarkerFile.Read(dir), write ?? MarkerFile.WriteDurably);
        _ = markers.Change(MarkerRules.Started);
        return markers;
    }

    /// <summary>The last good source's copy, if there is one.</summary>
    public SourceSet? LastGoodSource()
    {
        return State.LastGood is { } hash ? CopyOf(hash) : null;
    }

    // The copy of the source of `hash`, if all of it is there (a host may end as it removes one).
    SourceSet? CopyOf(string hash)
    {
        var dir = MarkerFile.LastGoodCopy(_dir, hash);
        if (!Directory.Exists(dir)) return null;
        var source = SourceSet.Read(dir);
        return source.Hash == hash ? source : null;
    }

    public void BeginTrial(string hash) => _ = Change(s => MarkerRules.TrialBegun(s, hash));

    /// <summary>Drops the crash counts of every hash but <paramref name="sources"/>, the sources the host may still compile (J-5859).</summary>
    public void KeepCrashesOf(IReadOnlyCollection<string> sources) => _ = Change(s => MarkerRules.CrashesKept(s, sources));

    /// <summary>The source of <paramref name="hash"/> starts to compile: its compile is on trial (the last good one's counts nothing, <see cref="MarkerRules.Started"/>).</summary>
    public void BeginCompile(string hash) => _ = Change(s => MarkerRules.CompileBegun(s, hash));

    /// <summary>The compile of <paramref name="hash"/> ended, whether it built or not.</summary>
    public void EndCompile(string hash) => _ = Change(s => MarkerRules.CompileEnded(s, hash));

    public void Activated(string hash, bool trusted) => _ = Change(s => MarkerRules.Activated(s, hash, trusted));

    public void AbandonTrial(string? stillOnTrial) => _ = Change(s => MarkerRules.TrialAbandoned(s, stillOnTrial));

    public void FailTrial(string hash, string? stillOnTrial = null) => _ = Change(s => MarkerRules.TrialFailed(s, hash, stillOnTrial));

    /// <summary>
    /// As <see cref="Promote(SourceSet)"/>, off the caller's thread: a slow disk may take longer
    /// than kokeWM waits for three answers, and the session's thread answers it (issue #68).
    /// </summary>
    public Promotion BeginPromotion(SourceSet source)
    {
        var promotion = new Promotion();
        promotion.Writing = Task.Run(() => Promote(source, promotion));
        return promotion;
    }

    /// <summary>
    /// Whether <paramref name="promotion"/> was made; one that was not yet is called off, and
    /// changes the markers no more. Does not wait for the source's copy, only for a change of the
    /// markers being written, as any other change does.
    /// </summary>
    public bool Settle(Promotion promotion)
    {
        lock (_lock)
        {
            if (promotion.Stands == Promotion.Outcome.Underway) promotion.Stands = Promotion.Outcome.CalledOff;
            return promotion.Stands == Promotion.Outcome.Made;
        }
    }

    /// <summary>Makes <paramref name="source"/> the last good one, its copy first.</summary>
    public void Promote(SourceSet source) => Promote(source, new Promotion());

    void Promote(SourceSet source, Promotion promotion)
    {
        lock (_copies)
        {
            var dir = MarkerFile.LastGoodCopy(_dir, source.Hash);
            if (CopyOf(source.Hash) is null)
            {
                if (Directory.Exists(dir)) Directory.Delete(dir, recursive: true);
                var making = dir + ".tmp";
                if (Directory.Exists(making)) Directory.Delete(making, recursive: true);
                foreach (var file in source.Files)
                {
                    var path = Path.Combine(making, file.Name);
                    Directory.CreateDirectory(Path.GetDirectoryName(path)!);
                    _write(path, file.Text);
                }
                Directory.CreateDirectory(making);
                Directory.Move(making, dir);
                Native.SyncDirectory(Path.GetDirectoryName(dir)!);
            }
            lock (_lock)
            {
                if (promotion.Stands != Promotion.Outcome.Underway || !Change(s => MarkerRules.Promoted(s, source.Hash))) return;
                promotion.Stands = Promotion.Outcome.Made;
            }
            // Only once it is the last good one: until then the markers name another's copy.
            foreach (var other in Directory.EnumerateDirectories(Path.GetDirectoryName(dir)!))
            {
                if (Path.GetFileName(other) != source.Hash) Directory.Delete(other, recursive: true);
            }
        }
    }

    public void EndWell() => _ = Change(MarkerRules.EndedWell);

    /// <summary>
    /// A call of the generation of <paramref name="hash"/> hung (from the watchdog's thread): the
    /// last change, as the host ends at once.
    /// </summary>
    public void Hang(string hash) => _ = Change(s => MarkerRules.Hung(s, hash), End.Hang);

    /// <summary>
    /// The host got SIGTERM or SIGHUP (from a signal's thread), which ends it: the last change,
    /// but for a hang the watchdog caught. Between two calls the run ended well (kokeWM, or the
    /// session around it, ends the host: a logout, at which the host got both, A16); during a
    /// call the markers stay as they are, so that the next start judges the generation that ran,
    /// even if the session's thread still ends the session as if kokeWM had closed it (kokeWM
    /// cut the host for answers that came too late, then ended it). Of two signals, the one
    /// whose handler takes the lock first makes the change.
    /// </summary>
    public void Terminated(bool callInFlight) => _ = Change(s => callInFlight ? s : MarkerRules.EndedWell(s), End.Signal);

    // Changes the markers by `rule`, unless the last change was made already (returns whether it
    // changed them): once the host is ending (a hang, SIGTERM or SIGHUP), what the session's
    // thread still does changes them no more. A hang still follows a signal's change: the
    // watchdog's thread may reach the markers after the handler of a signal that came as the
    // caught call ran (CX5 m1; the handler takes that call for one in flight, CX5R).
    bool Change(Func<MarkerState, MarkerState> rule, End last = End.None)
    {
        lock (_lock)
        {
            bool follows = _end == End.None || (_end == End.Signal && last == End.Hang);
            if (!follows) return false;
            var next = rule(State);
            foreach (var write in MarkerFile.Writes(State, next)) _write(Path.Combine(_dir, write.Path), write.Text);
            State = next;
            if (last != End.None) _end = last;
            return true;
        }
    }
}
