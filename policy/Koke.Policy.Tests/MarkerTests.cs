// SPDX-License-Identifier: GPL-3.0-or-later
using System.Collections.Immutable;
using Koke.Policy.Host;

namespace Koke.Policy.Tests;

/// <summary>
/// The markers (m3-plan 3.29, A16; ADR-023's table): what a start makes of the last run's end,
/// and how a source goes from pending to the last good one or aside.
/// </summary>
public class MarkerTests
{
    const string L = "1111111111111111111111111111111111111111111111111111111111111111";
    const string P = "2222222222222222222222222222222222222222222222222222222222222222";
    const string C = "3333333333333333333333333333333333333333333333333333333333333333";
    const string B = Generation.Builtin;

    static MarkerState State(string? running = null, string? pending = null, string? lastGood = null, string[]? quarantined = null, int crashes = 0, string crashed = L, string? compiling = null) => new()
    {
        Running = running,
        Pending = pending,
        Compiling = compiling,
        LastGood = lastGood,
        Quarantined = [.. quarantined ?? []],
        Crashes = crashes > 0 ? ImmutableDictionary<string, int>.Empty.Add(crashed, crashes) : ImmutableDictionary<string, int>.Empty,
    };

    static string Text(MarkerState s) =>
        $"running={s.Running} pending={s.Pending} compiling={s.Compiling} last-good={s.LastGood} quarantined=[{string.Join(',', s.Quarantined.Order())}] " +
        $"crashes=[{string.Join(',', s.Crashes.OrderBy(c => c.Key).Select(c => $"{c.Key[..1]}:{c.Value}"))}]";

    static readonly Dictionary<string, (MarkerState Before, MarkerState After)> StartsTable = new()
    {
        { "a clean end", (State(lastGood: L), State(running: B, lastGood: L)) },
        // A16: the run ended well, so what was pending is tried again, not put aside.
        { "a clean end with a source pending", (State(pending: P, lastGood: L), State(running: B, lastGood: L)) },
        { "a bad end during a trial", (State(running: P, pending: P, lastGood: L), State(running: B, lastGood: L, quarantined: [P])) },
        { "a bad end as a trial started", (State(running: L, pending: P, lastGood: L), State(running: B, lastGood: L, quarantined: [P])) },
        { "a bad end of the last good one", (State(running: L, lastGood: L), State(running: B, lastGood: L, crashes: 1)) },
        { "a second bad end of it", (State(running: L, lastGood: L, crashes: 1), State(running: B, lastGood: L, crashes: 2)) },
        { "its third bad end", (State(running: L, lastGood: L, crashes: 2), State(running: B, quarantined: [L])) },
        { "a bad end of the built-in policy", (State(running: B, lastGood: L), State(running: B, lastGood: L)) },
        // J-5789: a host that dies compiling a source not trusted yet counts the end against that
        // source, not against the last good one that ran, and puts it aside at the third.
        { "a bad end while a new source compiled", (State(running: L, lastGood: L, compiling: C), State(running: B, lastGood: L, crashes: 1, crashed: C)) },
        { "a second bad end while it compiled", (State(running: L, lastGood: L, compiling: C, crashes: 1, crashed: C), State(running: B, lastGood: L, crashes: 2, crashed: C)) },
        { "its third bad end while it compiled", (State(running: L, lastGood: L, compiling: C, crashes: 2, crashed: C), State(running: B, lastGood: L, quarantined: [C])) },
        { "a bad end while a source compiled during a trial", (State(running: P, pending: P, lastGood: L, compiling: C), State(running: B, lastGood: L, quarantined: [P], crashes: 1, crashed: C)) },
        { "a bad end of the built-in policy while a source compiled", (State(running: B, compiling: C), State(running: B, crashes: 1, crashed: C)) },
        { "a clean end while a source compiled", (State(lastGood: L, compiling: C), State(running: B, lastGood: L)) },
    };

    public static TheoryData<string> Starts => new(StartsTable.Keys);

    [Theory]
    [MemberData(nameof(Starts))]
    public void AStartJudgesTheLastRunsEnd(string what)
    {
        var (before, after) = StartsTable[what];
        Assert.Equal(Text(after), Text(MarkerRules.Started(before)));
    }

    static readonly Dictionary<string, (MarkerState Before, Func<MarkerState, MarkerState> Rule, MarkerState After)> ChangesTable = new()
    {
        { "a trial begins", (State(running: B, lastGood: L), s => MarkerRules.TrialBegun(s, P), State(running: B, pending: P, lastGood: L)) },
        { "its generation runs", (State(running: B, pending: P), s => MarkerRules.Activated(s, P, trusted: false), State(running: P, pending: P)) },
        { "the last good one runs in its place", (State(running: P, pending: P, lastGood: L), s => MarkerRules.Activated(s, L, trusted: true), State(running: L, lastGood: L)) },
        { "it does not start", (State(running: B, pending: P), s => MarkerRules.TrialAbandoned(s, stillOnTrial: null), State(running: B)) },
        // C5-04: the generation on trial goes on, and so does its trial.
        { "another does not start during a trial", (State(running: P, pending: L), s => MarkerRules.TrialAbandoned(s, stillOnTrial: P), State(running: P, pending: P)) },
        { "it fails", (State(running: P, pending: P, lastGood: L), s => MarkerRules.TrialFailed(s, P), State(running: P, lastGood: L, quarantined: [P])) },
        { "it is promoted", (State(running: P, pending: P, lastGood: L, crashes: 1, crashed: P), s => MarkerRules.Promoted(s, P), State(running: P, lastGood: P)) },
        // A source put aside, tried again as the user restarted the policy: put aside until it is trusted.
        { "a source put aside is tried again", (State(running: B, lastGood: L, quarantined: [P]), s => MarkerRules.TrialBegun(s, P), State(running: B, pending: P, lastGood: L, quarantined: [P])) },
        { "a source put aside is promoted", (State(running: P, pending: P, lastGood: L, quarantined: [P, C]), s => MarkerRules.Promoted(s, P), State(running: P, lastGood: P, quarantined: [C])) },
        { "kokeWM closes the session", (State(running: L, lastGood: L, crashes: 2), MarkerRules.EndedWell, State(lastGood: L)) },
        // H4: the watchdog caught a call that ran past its limit; the host ends at once.
        { "a call of the generation on trial hangs", (State(running: P, pending: P, lastGood: L), s => MarkerRules.Hung(s, P), State(lastGood: L, quarantined: [P])) },
        { "the entry of a source on trial hangs", (State(running: L, pending: P, lastGood: L), s => MarkerRules.Hung(s, P), State(lastGood: L, quarantined: [P])) },
        { "a call of the last good one hangs", (State(running: L, lastGood: L, crashes: 1), s => MarkerRules.Hung(s, L), State(quarantined: [L])) },
        { "a source not trusted yet begins to compile", (State(running: L, lastGood: L), s => MarkerRules.CompileBegun(s, C), State(running: L, lastGood: L, compiling: C)) },
        { "its compile ends", (State(running: L, lastGood: L, compiling: C), s => MarkerRules.CompileEnded(s, C), State(running: L, lastGood: L)) },
        { "another's compile ends", (State(running: L, lastGood: L, compiling: C), s => MarkerRules.CompileEnded(s, P), State(running: L, lastGood: L, compiling: C)) },
        { "kokeWM closes the session while a source compiles", (State(running: L, lastGood: L, compiling: C), MarkerRules.EndedWell, State(lastGood: L)) },
        { "a call hangs while a source compiles", (State(running: L, lastGood: L, compiling: C), s => MarkerRules.Hung(s, L), State(quarantined: [L])) },
    };

    public static TheoryData<string> Changes => new(ChangesTable.Keys);

    [Theory]
    [MemberData(nameof(Changes))]
    public void TheMarkersChangeAsTheTableSays(string what)
    {
        var (before, rule, after) = ChangesTable[what];
        Assert.Equal(Text(after), Text(rule(before)));
    }

    public static TheoryData<string> StartsAndChanges => new([.. StartsTable.Keys, .. ChangesTable.Keys]);

    /// <summary>
    /// A host that ends while it writes a change of the markers (a kill, a power cut) is judged
    /// at its next start as if it had ended before the change or after it, whichever of the two
    /// tables' changes it was (C5-05).
    /// </summary>
    [Theory]
    [MemberData(nameof(StartsAndChanges))]
    public void AChangeCutShortIsJudgedAsIfItEndedBeforeOrAfterIt(string what)
    {
        var (before, after) = StartsTable.TryGetValue(what, out var start)
            ? (start.Before, MarkerRules.Started(start.Before))
            : (ChangesTable[what].Before, ChangesTable[what].Rule(ChangesTable[what].Before));
        string[] judged = [Text(MarkerRules.Started(before)), Text(MarkerRules.Started(after))];
        var writes = MarkerFile.Writes(before, after);
        for (int done = 0; done <= writes.Count; done++)
        {
            using var dir = new TempDir();
            var state = PrivateDirectory.Ensure(dir.Sub("state"));
            foreach (var write in MarkerFile.Writes(new MarkerState(), before)) MarkerFile.WriteDurably(Path.Combine(state, write.Path), write.Text);
            Assert.Equal(Text(before), Text(MarkerFile.Read(state)));
            foreach (var write in writes.Take(done)) MarkerFile.WriteDurably(Path.Combine(state, write.Path), write.Text);
            var next = Text(PolicyMarkers.Open(state).State);
            Assert.True(judged.Contains(next), $"cut after {done} of {writes.Count} writes, the next start makes {next}; it should make {string.Join(" or ", judged)}");
        }
    }

    /// <summary>The markers are one file of a private directory, which the next start reads back.</summary>
    [Fact]
    public void TheMarkersAreOnTheDiskForTheNextStart()
    {
        using var dir = new TempDir();
        var state = dir.Sub("state");
        var markers = PolicyMarkers.Open(state);
        Assert.Equal($"running {B}\n", File.ReadAllText(Path.Combine(state, "state")));
        Assert.Equal(UnixFileMode.UserRead | UnixFileMode.UserWrite | UnixFileMode.UserExecute, File.GetUnixFileMode(state));
        markers.BeginTrial(P);
        markers.Activated(P, trusted: false);
        Assert.Equal($"running {P}\npending {P}\n", File.ReadAllText(Path.Combine(state, "state")));

        // The host dies on trial: the next start puts the source aside.
        var next = PolicyMarkers.Open(state);
        Assert.Contains(P, next.State.Quarantined);
        Assert.Equal(Text(next.State), Text(MarkerFile.Read(state)));
        Assert.Null(MarkerFile.Read(state).Pending);

        next.EndWell();
        Assert.Null(MarkerFile.Read(state).Running);
        Assert.Contains(P, PolicyMarkers.Open(state).State.Quarantined);
    }

    /// <summary>
    /// Once the watchdog caught a hang, the markers change no more: the session's thread may still
    /// run until the host ends, and must not undo what the hang wrote (or clear it as a good end).
    /// </summary>
    [Fact]
    public void AfterAHangTheMarkersChangeNoMore()
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        markers.BeginTrial(P);
        markers.Activated(P, trusted: false);
        markers.Hang(P);
        markers.Activated(L, trusted: true);
        markers.EndWell();
        Assert.Equal(Text(State(quarantined: [P])), Text(MarkerFile.Read(dir.Sub("state"))));
    }

    /// <summary>
    /// A16 at a logout: SIGTERM between two calls ends the run well (a source saved just before is
    /// tried again at the next start), and nothing after it changes the markers. The host makes
    /// the same change at SIGHUP, which a logout sends too (daily-use fix 5).
    /// </summary>
    [Fact]
    public void ASigtermBetweenCallsEndsTheRunWell()
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        markers.BeginTrial(P);
        markers.Activated(P, trusted: false);
        markers.Terminated(callInFlight: false);
        markers.Activated(L, trusted: true);
        Assert.Equal(Text(State(pending: P)), Text(MarkerFile.Read(dir.Sub("state"))));
        var next = PolicyMarkers.Open(dir.Sub("state"));
        Assert.DoesNotContain(P, next.State.Quarantined);
    }

    /// <summary>
    /// SIGTERM during a call (kokeWM cut a host whose answers came too late, say) leaves the run's
    /// end bad: the session's thread, which may still end the session as if kokeWM had closed it,
    /// does not clear the running marker, so the next start judges the generation. SIGHUP during
    /// a call does the same.
    /// </summary>
    [Fact]
    public void ASigtermDuringACallLeavesTheRunEndedBadly()
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        markers.BeginTrial(P);
        markers.Activated(P, trusted: false);
        markers.Terminated(callInFlight: true);
        markers.EndWell();
        Assert.Equal(Text(State(running: P, pending: P)), Text(MarkerFile.Read(dir.Sub("state"))));
        Assert.Contains(P, PolicyMarkers.Open(dir.Sub("state")).State.Quarantined);
    }

    /// <summary>
    /// CX5 m1: a hang the watchdog caught is still recorded when a signal made its change first
    /// (the hung call returned, and SIGTERM or SIGHUP took it for a time between calls, before the
    /// watchdog's thread reached the markers): the source is put aside, as the hang says, and the
    /// session's thread changes nothing after it.
    /// </summary>
    [Fact]
    public void AHangCaughtBeforeASignalsChangeIsStillRecorded()
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        markers.BeginTrial(P);
        markers.Activated(P, trusted: false);
        markers.Terminated(callInFlight: false);
        markers.Hang(P);
        markers.EndWell();
        Assert.Equal(Text(State(quarantined: [P])), Text(MarkerFile.Read(dir.Sub("state"))));
    }

    /// <summary>A line of the state that is not a marker, or names no hash, says nothing.</summary>
    [Fact]
    public void AStateLineThatIsNoMarkerSaysNothing()
    {
        using var dir = new TempDir();
        var state = PrivateDirectory.Ensure(dir.Sub("state"));
        File.WriteAllText(Path.Combine(state, "state"),
            $"running {P}\npending not-a-hash\nsomething {L}\nlast-good {L} {P}\nquarantined {L}\ncrashes {P} -1\ncrashes {L} 2\ncompiling {C} {L}\n\n");
        Assert.Equal(Text(State(running: P, quarantined: [L], crashes: 2)), Text(MarkerFile.Read(state)));
    }

    /// <summary>The last good source is kept as a copy, from which it can be compiled again.</summary>
    [Fact]
    public void TheLastGoodSourceIsKeptAsACopy()
    {
        using var dir = new TempDir();
        var source = Samples.Source(dir, "Binds");
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        Assert.Null(markers.LastGoodSource());
        markers.Promote(source);
        var copy = PolicyMarkers.Open(dir.Sub("state")).LastGoodSource();
        Assert.Equal(source.Hash, copy?.Hash);
        Assert.Equal(source.Files, copy?.Files);
        Assert.StartsWith(dir.Sub("state"), copy?.Directory);
    }

    /// <summary>A16: a source saved just before a clean logout is tried again at the next start, not put aside.</summary>
    [Fact]
    public void ASourcePendingAtACleanEndIsNotPutAside()
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        markers.BeginTrial(P);
        markers.Activated(P, trusted: false);
        markers.EndWell();
        var next = PolicyMarkers.Open(dir.Sub("state"));
        Assert.DoesNotContain(P, next.State.Quarantined);
        Assert.Null(next.State.Pending);
    }

    [Fact]
    public void TheStateDirectoryMustBePrivate()
    {
        using var dir = new TempDir();
        var open = dir.Sub("open");
        Directory.CreateDirectory(open);
        File.SetUnixFileMode(open, (UnixFileMode)0b111_101_111);
        Assert.Throws<UnsafeDirectoryException>(() => PolicyMarkers.Open(open));
    }
}

/// <summary>
/// The generations a host starts with (m3-plan 3.29, 3.31): the last good one from the cache at
/// once, then the source as it is now, unless it was put aside or is the last good one.
/// </summary>
public class FeedTests
{
    /// <summary>A builder whose cache holds what it was told, and which builds anything else.</summary>
    sealed class FakeGenerations(params string[] cached) : IGenerationSource
    {
        public List<string> Built { get; } = [];

        public PolicyImage? Cached(SourceSet source) =>
            cached.Contains(source.Files.Single().Name) ? new PolicyImage(source, [1]) : null;

        public Task<GenerationBuild> BuildAsync(SourceSet source, CancellationToken ct = default)
        {
            Built.Add(source.Files.Single().Name);
            return Task.FromResult(new GenerationBuild(source, new PolicyImage(source, [2]), []));
        }

        public Task<GenerationBuild> RebuildAsync(SourceSet source, CancellationToken ct = default) => BuildAsync(source, ct);

        public List<string> WarmedUp { get; } = [];

        public Task WarmUpAsync(SourceSet source, CancellationToken ct = default)
        {
            WarmedUp.Add(source.Files.Single().Name);
            return Task.CompletedTask;
        }
    }

    static async Task<List<string>> Offered(FakeGenerations generations, PolicyMarkers markers, string source, StringWriter? log = null)
    {
        var offered = new List<string>();
        await new GenerationFeed(generations, markers, source, log ?? new StringWriter(), "koke-policy-test")
            .RunAsync(image => offered.Add(image.Source.Files.Single().Name), CancellationToken.None);
        return offered;
    }

    [Fact]
    public async Task TheLastGoodComesFromTheCacheAndThenTheSourceIsBuilt()
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        markers.Promote(Samples.Source(dir, "Binds"));
        var current = Samples.Source(dir, "BindsNothing");
        var generations = new FakeGenerations("Binds.cs");
        Assert.Equal(["Binds.cs", "BindsNothing.cs"], await Offered(generations, markers, current.Directory));
        Assert.Equal(["BindsNothing.cs"], generations.Built);
    }

    [Fact]
    public async Task TheLastGoodIsBuiltWhenTheSourceIsIt()
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        var current = Samples.Source(dir, "Binds");
        markers.Promote(current);
        var generations = new FakeGenerations();
        Assert.Equal(["Binds.cs"], await Offered(generations, markers, current.Directory));
        Assert.Equal(["Binds.cs"], generations.Built);
    }

    /// <summary>
    /// A last good source the cache does not hold (compiled against another SDK, say) is built
    /// again from its copy before the source as it is now, so that the trial of that source goes
    /// back to it when it fails (m3-plan 3.31, A10).
    /// </summary>
    [Fact]
    public async Task TheLastGoodIsBuiltAgainBeforeTheSourceWhenTheCacheLostIt()
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        markers.Promote(Samples.Source(dir, "Binds"));
        var current = Samples.Source(dir, "BindsNothing");
        var generations = new FakeGenerations();
        Assert.Equal(["Binds.cs", "BindsNothing.cs"], await Offered(generations, markers, current.Directory));
        Assert.Equal(["Binds.cs", "BindsNothing.cs"], generations.Built);
    }

    [Fact]
    public async Task ASourcePutAsideIsNotBuilt()
    {
        using var dir = new TempDir();
        var current = Samples.Source(dir, "Throws");
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        markers.BeginTrial(current.Hash);
        markers.Activated(current.Hash, trusted: false);
        markers = PolicyMarkers.Open(dir.Sub("state"));
        var log = new StringWriter();
        var generations = new FakeGenerations();
        Assert.Empty(await Offered(generations, markers, current.Directory, log));
        Assert.Empty(generations.Built);
        Assert.Contains("was put aside", log.ToString());
    }

    // The markers of a host whose source `hash` was put aside.
    static PolicyMarkers PutAside(TempDir dir, string hash)
    {
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        markers.BeginTrial(hash);
        markers.FailTrial(hash);
        return markers;
    }

    /// <summary>
    /// The user restarted the policy (issue #65): a source put aside after it failed as it ran is
    /// compiled again, whatever the cache holds, and offered after the last good one. It stays put
    /// aside until it passes its trial, so that a host kokeWM starts by itself does not try it.
    /// </summary>
    [Fact]
    public async Task ARestartTheUserAskedForTriesASourcePutAsideAgain()
    {
        using var dir = new TempDir();
        var putAside = Save(dir, "// put aside");
        var markers = PutAside(dir, putAside.Hash);
        var lastGood = Samples.Source(dir, "Binds");
        markers.Promote(lastGood);
        var heard = new Heard();
        var builder = new Builder();
        List<string> offered = [];
        Task Start(bool retry) => new GenerationFeed(builder, markers, putAside.Directory, new StringWriter(), "koke-policy-test", heard, retry: retry)
            .RunAsync(image => offered.Add(image.Source.Hash), CancellationToken.None);

        await Start(retry: true);
        Assert.Equal([lastGood.Hash, putAside.Hash], offered);
        Assert.Equal([putAside.Hash], builder.Rebuilt);
        Assert.Empty(heard.Lines);
        Assert.Contains(putAside.Hash, markers.State.Quarantined);

        offered.Clear();
        await Start(retry: false);
        Assert.Equal([lastGood.Hash], offered);
        Assert.StartsWith($"failed {putAside.Hash} was put aside", heard.Lines.Single());
    }

    /// <summary>A source put aside that does not compile either as the user restarts the policy is said not to compile, and stays put aside.</summary>
    [Fact]
    public async Task ASourcePutAsideThatDoesNotCompileAgainStaysPutAside()
    {
        using var dir = new TempDir();
        var putAside = Save(dir, "BROKEN");
        var markers = PutAside(dir, putAside.Hash);
        var heard = new Heard();
        List<PolicyImage> offered = [];
        await new GenerationFeed(new Builder(), markers, putAside.Directory, new StringWriter(), "koke-policy-test", heard, retry: true)
            .RunAsync(offered.Add, CancellationToken.None);
        Assert.Empty(offered);
        Assert.StartsWith($"failed {putAside.Hash} does not compile", heard.Lines.Single());
        Assert.Contains(putAside.Hash, markers.State.Quarantined);
        Assert.Null(markers.State.Compiling);
    }

    /// <summary>The restart is for the source as it was then: a save back to a source put aside is not built by it.</summary>
    [Fact]
    public async Task ARestartTriesNoSaveOfASourcePutAside()
    {
        using var dir = new TempDir();
        var putAside = Save(dir, "// put aside");
        var markers = PutAside(dir, putAside.Hash);
        var current = Save(dir, "// current");
        var heard = new Heard();
        var builder = new Builder();
        await using var feed = new Watching(builder, markers, current.Directory, heard, retry: true);
        Assert.True(feed.WaitFor(() => feed.Offered.Count == 1));
        Save(dir, "// put aside");
        Assert.True(feed.WaitFor(() => !heard.Lines.IsEmpty));
        Assert.StartsWith($"failed {putAside.Hash} was put aside", heard.Lines.Single());
        Assert.Equal([current.Hash], feed.Offered);
    }

    /// <summary>Nor is one saved while the last good source compiles again: the source as it was at the restart is the one asked for.</summary>
    [Fact]
    public async Task ARestartTriesNoSourcePutAsideSavedWhileTheLastGoodCompiles()
    {
        using var dir = new TempDir();
        var putAside = Save(dir, "// put aside");
        var markers = PutAside(dir, putAside.Hash);
        markers.Promote(Samples.Source(dir, "Binds"));
        var current = Save(dir, "// current");
        var builder = new Builder();
        List<string> offered = [];
        await new GenerationFeed(builder, markers, current.Directory, new StringWriter(), "koke-policy-test", retry: true).RunAsync(image =>
        {
            // The last good one has just compiled, and the source is not read again yet.
            if (offered.Count == 0) Save(dir, "// put aside");
            offered.Add(image.Source.Hash);
        }, CancellationToken.None);
        Assert.Equal([markers.State.LastGood!], offered);
        Assert.Empty(builder.Rebuilt);
    }

    /// <summary>A save back to the source on trial again is built, as one back to any source on trial is, and not said to be put aside.</summary>
    [Fact]
    public async Task ASaveBackToASourceOnTrialAgainIsBuilt()
    {
        using var dir = new TempDir();
        var retried = Save(dir, "// put aside");
        var markers = PutAside(dir, retried.Hash);
        var heard = new Heard();
        await using var feed = new Watching(new Builder(), markers, retried.Directory, heard, retry: true);
        Assert.True(feed.WaitFor(() => feed.Offered.Count == 1));
        markers.BeginTrial(retried.Hash);
        Save(dir, "// BROKEN");
        Assert.True(feed.WaitFor(() => !heard.Lines.IsEmpty));
        Save(dir, "// put aside");
        Assert.True(feed.WaitFor(() => feed.Offered.Count == 2));
        Assert.Equal([retried.Hash, retried.Hash], feed.Offered);
        Assert.Contains("does not compile", heard.Lines.Single());
    }

    /// <summary>The last good source whose copy is gone runs from the cache too, as at every start.</summary>
    [Fact]
    public async Task ARestartRunsTheLastGoodSourceFromTheCacheWithoutItsCopy()
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        var current = Save(dir, "// current");
        markers.Promote(current);
        Directory.Delete(MarkerFile.LastGoodCopy(dir.Sub("state"), current.Hash), recursive: true);
        var builder = new Builder();
        await new GenerationFeed(builder, markers, current.Directory, new StringWriter(), "koke-policy-test", retry: true).RunAsync(_ => { }, CancellationToken.None);
        Assert.Equal([current.Hash], builder.Built);
        Assert.Empty(builder.Rebuilt);
    }

    /// <summary>The last good source runs from the cache at once as the user restarts the policy too: it is not compiled again.</summary>
    [Fact]
    public async Task ARestartRunsTheLastGoodSourceFromTheCache()
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        var current = Samples.Source(dir, "Binds");
        markers.Promote(current);
        var generations = new FakeGenerations("Binds.cs");
        List<string> offered = [];
        await new GenerationFeed(generations, markers, current.Directory, new StringWriter(), "koke-policy-test", retry: true)
            .RunAsync(image => offered.Add(image.Source.Hash), CancellationToken.None);
        Assert.Equal([current.Hash], offered);
        Assert.Empty(generations.Built);
    }

    [Fact]
    public async Task ASourceThatDoesNotCompileIsLoggedWithItsDiagnostics()
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        var current = Samples.Source(dir, "DoesNotCompile");
        var log = new StringWriter();
        using var compiler = new Koke.Policy.Compiler.PolicyCompiler(
            Koke.Policy.Compiler.ReferenceSet.Load(TextWriter.Null), Koke.Policy.Compiler.GeneratorSet.Load());
        var generations = new Koke.Policy.Compiler.CompiledGenerations(
            compiler, new Koke.Policy.Compiler.CompileCache(dir.Sub("cache")),
            new Koke.Policy.Compiler.CompileIdentity(Guid.Empty, Guid.Empty, Guid.Empty, Guid.Empty, "", "", "", ""));
        var offered = new List<PolicyImage>();
        await new GenerationFeed(generations, markers, current.Directory, log, "koke-policy-test").RunAsync(offered.Add, CancellationToken.None);
        Assert.Empty(offered);
        Assert.Contains("does not compile", log.ToString());
        Assert.Matches(@"DoesNotCompile\.cs\(9,\d+\): error CS0117", log.ToString());
    }

    /// <summary>A builder of the watch's tests: it compiles every source but those whose text says <c>BROKEN</c>.</summary>
    sealed class Builder : IGenerationSource
    {
        readonly System.Collections.Concurrent.ConcurrentQueue<string> _built = new(), _rebuilt = new();
        int _warmed;

        public IReadOnlyCollection<string> Built => _built;

        public IReadOnlyCollection<string> Rebuilt => _rebuilt;

        public int WarmedUp => Volatile.Read(ref _warmed);

        public PolicyImage? Cached(SourceSet source) => null;

        public Task<GenerationBuild> BuildAsync(SourceSet source, CancellationToken ct = default)
        {
            _built.Enqueue(source.Hash);
            return Task.FromResult(source.Files.Any(f => f.Text.Contains("BROKEN"))
                ? new GenerationBuild(source, null, ["Policy.cs(1,1): error CS1002: ; expected"])
                : new GenerationBuild(source, new PolicyImage(source, [3]), []));
        }

        public Task<GenerationBuild> RebuildAsync(SourceSet source, CancellationToken ct = default)
        {
            _rebuilt.Enqueue(source.Hash);
            return BuildAsync(source, ct);
        }

        public Task WarmUpAsync(SourceSet source, CancellationToken ct = default)
        {
            Interlocked.Increment(ref _warmed);
            return Task.CompletedTask;
        }
    }

    /// <summary>What the report heard.</summary>
    sealed class Heard : IPolicyReport
    {
        public System.Collections.Concurrent.ConcurrentQueue<string> Lines { get; } = new();

        public void Running(int number, string hash, bool onTrial) => Lines.Enqueue($"running {number} {hash} {onTrial}");

        public void Failed(string hash, string problem, IReadOnlyList<string> details) =>
            Lines.Enqueue($"failed {hash} {problem}: {string.Join(" | ", details)}");
    }

    /// <summary>A feed that watches its source, in the background, and the images it offered.</summary>
    sealed class Watching : IAsyncDisposable
    {
        readonly CancellationTokenSource _stop = new();
        readonly Task _feed;

        public System.Collections.Concurrent.ConcurrentQueue<string> Offered { get; } = new();

        public Watching(IGenerationSource generations, PolicyMarkers markers, string source, IPolicyReport? report = null, bool retry = false)
        {
            var feed = new GenerationFeed(generations, markers, source, new StringWriter(), "koke-policy-test", report, retry: retry);
            _feed = Task.Run(() => feed.WatchAsync(image => Offered.Enqueue(image.Source.Hash), _stop.Token, TimeSpan.FromMilliseconds(50)));
        }

        public bool WaitFor(Func<bool> done, int seconds = 10)
        {
            var clock = System.Diagnostics.Stopwatch.StartNew();
            while (!done())
            {
                if (clock.Elapsed > TimeSpan.FromSeconds(seconds)) return false;
                Thread.Sleep(10);
            }
            return true;
        }

        public async ValueTask DisposeAsync()
        {
            _stop.Cancel();
            await _feed;
        }
    }

    static SourceSet Save(TempDir dir, string text)
    {
        var path = dir.Sub("policy");
        Directory.CreateDirectory(path);
        File.WriteAllText(Path.Combine(path, "Policy.cs"), text);
        return SourceSet.Read(path);
    }

    /// <summary>H5: each save of the source is built and offered, once its writes are quiet; a save that changed nothing is not.</summary>
    [Fact]
    public async Task ASavedSourceIsBuiltAndOffered()
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        var first = Save(dir, "// first");
        var builder = new Builder();
        await using var feed = new Watching(builder, markers, first.Directory);
        Assert.True(feed.WaitFor(() => feed.Offered.Count == 1));

        var second = Save(dir, "// second");
        Assert.True(feed.WaitFor(() => feed.Offered.Count == 2));
        Assert.Equal([first.Hash, second.Hash], feed.Offered);

        Save(dir, "// second");
        Thread.Sleep(500);
        Assert.Equal([first.Hash, second.Hash], builder.Built);
    }

    /// <summary>H5: a save that does not compile is reported with its diagnostics, and offers nothing; the next good one does.</summary>
    [Fact]
    public async Task ASaveThatDoesNotCompileIsReported()
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        var first = Save(dir, "// first");
        var heard = new Heard();
        await using var feed = new Watching(new Builder(), markers, first.Directory, heard);
        Assert.True(feed.WaitFor(() => feed.Offered.Count == 1));

        var broken = Save(dir, "// BROKEN");
        Assert.True(feed.WaitFor(() => !heard.Lines.IsEmpty));
        Assert.Equal([$"failed {broken.Hash} does not compile: Policy.cs(1,1): error CS1002: ; expected"], heard.Lines);
        var fixedUp = Save(dir, "// fixed");
        Assert.True(feed.WaitFor(() => feed.Offered.Count == 2));
        Assert.Equal([first.Hash, fixedUp.Hash], feed.Offered);
    }

    /// <summary>
    /// F (m7-plan 6's hot reload; 4.3): a save the translator refuses (a simulation's step that
    /// returns early, KOKE7017), built as the launcher builds a save, is reported as a save that
    /// does not compile with the translator's diagnostic, and offers nothing, so the generation
    /// before it runs on; it is neither on trial nor put aside, and the next good save is offered.
    /// </summary>
    [Fact]
    public async Task ASaveTheTranslatorRefusesIsReportedAndOffersNothing()
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        var policy = Samples.Text("BindsNothing");
        var first = Save(dir, policy);
        var heard = new Heard();
        using var compiler = new Koke.Policy.Compiler.PolicyCompiler(
            Koke.Policy.Compiler.ReferenceSet.Load(TextWriter.Null), Koke.Policy.Compiler.GeneratorSet.Load());
        var generations = new Koke.Policy.Compiler.CompiledGenerations(
            compiler, new Koke.Policy.Compiler.CompileCache(dir.Sub("cache")),
            new Koke.Policy.Compiler.CompileIdentity(Guid.Empty, Guid.Empty, Guid.Empty, Guid.Empty, "", "", "", ""));
        await using var feed = new Watching(generations, markers, first.Directory, heard);
        Assert.True(feed.WaitFor(() => feed.Offered.Count == 1, seconds: 120));

        var simulation = Path.Combine(first.Directory, "Wobble.cs");
        File.WriteAllText(simulation, Samples.Text("Simulations/Refusals/EarlyReturn"));
        var refused = SourceSet.Read(first.Directory);
        Assert.True(feed.WaitFor(() => !heard.Lines.IsEmpty, seconds: 120));
        var line = Assert.Single(heard.Lines);
        Assert.StartsWith($"failed {refused.Hash} does not compile: ", line);
        Assert.Matches(@"Wobble\.cs\(\d+,\d+\): error KOKE7017: ", line);
        Assert.Equal([first.Hash], feed.Offered);
        Assert.NotEqual(refused.Hash, markers.State.Pending);
        Assert.DoesNotContain(refused.Hash, markers.State.Quarantined);

        File.WriteAllText(simulation, "// The simulation taken out.\n");
        var fixedUp = SourceSet.Read(first.Directory);
        Assert.True(feed.WaitFor(() => feed.Offered.Count == 2, seconds: 120));
        Assert.Equal([first.Hash, fixedUp.Hash], feed.Offered);
    }

    /// <summary>H5: a save of a source put aside is not built (it failed as it is); a change to it is tried.</summary>
    [Fact]
    public async Task ASaveOfASourcePutAsideIsNotBuilt()
    {
        using var dir = new TempDir();
        var putAside = Save(dir, "// put aside");
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        markers.BeginTrial(putAside.Hash);
        markers.FailTrial(putAside.Hash);
        var heard = new Heard();
        var builder = new Builder();
        await using var feed = new Watching(builder, markers, putAside.Directory, heard);
        Assert.True(feed.WaitFor(() => !heard.Lines.IsEmpty));
        Assert.StartsWith($"failed {putAside.Hash} was put aside", heard.Lines.Single());
        Assert.Empty(builder.Built);

        var changed = Save(dir, "// changed");
        Assert.True(feed.WaitFor(() => feed.Offered.Count == 1));
        Assert.Equal([changed.Hash], feed.Offered);
    }

    /// <summary>
    /// H5 (m3-plan 3.29): a watching host warms the compiler up once it offered the generations it
    /// starts with, so that the first save compiles warm; one that does not watch never does.
    /// </summary>
    [Fact]
    public async Task AWatchingHostWarmsTheCompilerUp()
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        var current = Save(dir, "// current");
        var builder = new Builder();
        await using (var feed = new Watching(builder, markers, current.Directory))
        {
            Assert.True(feed.WaitFor(() => builder.WarmedUp == 1));
        }
        var once = new Builder();
        await new GenerationFeed(once, markers, current.Directory, new StringWriter(), "koke-policy-test").RunAsync(_ => { }, CancellationToken.None);
        Assert.Equal(0, once.WarmedUp);
    }

    /// <summary>
    /// A builder whose cache holds the last good source and whose every compile kills the host:
    /// its compile never ends, so the feed leaves the markers as a host that died there would.
    /// It notes what the markers on the disk said as each compile began.
    /// </summary>
    sealed class Dying(string state, string? cachedHash) : IGenerationSource
    {
        public List<string> Built { get; } = [];

        public List<string?> CompilingOnTheDisk { get; } = [];

        public List<string> WarmedUp { get; } = [];

        public PolicyImage? Cached(SourceSet source) => source.Hash == cachedHash ? new PolicyImage(source, [1]) : null;

        public Task<GenerationBuild> BuildAsync(SourceSet source, CancellationToken ct = default)
        {
            Built.Add(source.Hash);
            CompilingOnTheDisk.Add(MarkerFile.Read(state).Compiling);
            return new TaskCompletionSource<GenerationBuild>().Task;
        }

        public Task<GenerationBuild> RebuildAsync(SourceSet source, CancellationToken ct = default) => BuildAsync(source, ct);

        public Task WarmUpAsync(SourceSet source, CancellationToken ct = default)
        {
            WarmedUp.Add(source.Hash);
            return Task.CompletedTask;
        }
    }

    // A fresh host over `state`: its markers opened (the start's rule applied), its session running
    // the last good one as kokeWM's Welcome made it, and its feed started; the host dies in the
    // feed's first compile. Returns the markers it opened and the images it offered.
    static (PolicyMarkers Markers, List<string> Offered) HostThatDiesCompiling(string state, string? lastGood, string source, Dying builder)
    {
        var markers = PolicyMarkers.Open(state);
        if (lastGood is not null) markers.Activated(lastGood, trusted: true);
        var offered = new List<string>();
        _ = new GenerationFeed(builder, markers, source, new StringWriter(), "koke-policy-test")
            .RunAsync(image => offered.Add(image.Source.Hash), CancellationToken.None);
        return (markers, offered);
    }

    /// <summary>
    /// J-5789: a host that dies compiling a new source counts each death against that source (the
    /// trial's marker is on the disk before the compile), never against the last good one that
    /// runs; at the third the source is put aside, and the next hosts run the last good one
    /// without compiling it again (nor warming the compiler up on it).
    /// </summary>
    [Fact]
    public async Task DeathsCompilingANewSourceCountAgainstItNotAgainstTheLastGood()
    {
        using var dir = new TempDir();
        var state = dir.Sub("state");
        var lastGood = Save(dir, "// last good");
        PolicyMarkers.Open(state).Promote(lastGood);
        var current = Save(dir, "// new, and Roslyn dies on it");
        for (int death = 1; death <= MarkerRules.CrashesToQuarantine; death++)
        {
            var builder = new Dying(state, lastGood.Hash);
            var (markers, offered) = HostThatDiesCompiling(state, lastGood.Hash, current.Directory, builder);
            Assert.Equal(death - 1, markers.State.Crashes.GetValueOrDefault(current.Hash));
            Assert.False(markers.State.Crashes.ContainsKey(lastGood.Hash), $"death {death}: the last good one counted an end");
            Assert.Equal([lastGood.Hash], offered);
            Assert.Equal([current.Hash], builder.Built);
            Assert.Equal([current.Hash], builder.CompilingOnTheDisk);
        }
        var after = PolicyMarkers.Open(state);
        Assert.Contains(current.Hash, after.State.Quarantined);
        Assert.Equal(lastGood.Hash, after.State.LastGood);
        Assert.Empty(after.State.Crashes);
        after.Activated(lastGood.Hash, trusted: true);

        var next = new Dying(state, lastGood.Hash);
        var log = new StringWriter();
        var offeredNext = new System.Collections.Concurrent.ConcurrentQueue<string>();
        using (var stop = new CancellationTokenSource())
        {
            var watching = new GenerationFeed(next, after, current.Directory, log, "koke-policy-test")
                .WatchAsync(image => offeredNext.Enqueue(image.Source.Hash), stop.Token, TimeSpan.FromMilliseconds(50));
            var clock = System.Diagnostics.Stopwatch.StartNew();
            while (next.WarmedUp.Count == 0 && clock.Elapsed < TimeSpan.FromSeconds(10)) await Task.Delay(10);
            stop.Cancel();
            await watching;
        }
        Assert.Equal([lastGood.Hash], offeredNext);
        Assert.Empty(next.Built);
        Assert.Equal([lastGood.Hash], next.WarmedUp);
        Assert.Contains("was put aside", log.ToString());
        Assert.Null(MarkerFile.Read(state).Compiling);
    }

    /// <summary>A source put aside after it killed its compiles is compiled again once it changes, on trial again.</summary>
    [Fact]
    public void ASourcePutAsideForItsCompilesIsCompiledAgainOnceItChanges()
    {
        using var dir = new TempDir();
        var state = dir.Sub("state");
        var lastGood = Save(dir, "// last good");
        PolicyMarkers.Open(state).Promote(lastGood);
        var current = Save(dir, "// new, and Roslyn dies on it");
        for (int death = 1; death <= MarkerRules.CrashesToQuarantine; death++)
            HostThatDiesCompiling(state, lastGood.Hash, current.Directory, new Dying(state, lastGood.Hash));
        var changed = Save(dir, "// changed");
        var builder = new Dying(state, lastGood.Hash);
        var (markers, _) = HostThatDiesCompiling(state, lastGood.Hash, changed.Directory, builder);
        Assert.Contains(current.Hash, markers.State.Quarantined);
        Assert.Equal([changed.Hash], builder.Built);
        Assert.Equal([changed.Hash], builder.CompilingOnTheDisk);
        var after = PolicyMarkers.Open(state);
        Assert.Equal(1, after.State.Crashes.GetValueOrDefault(changed.Hash));
        Assert.Equal(lastGood.Hash, after.State.LastGood);
    }

    /// <summary>
    /// The last good one is never put aside for compiles that kill the host, however many: here a
    /// different new source each time (each counted once).
    /// </summary>
    [Fact]
    public void TheLastGoodIsNeverPutAsideForCompilesThatKillTheHost()
    {
        using var dir = new TempDir();
        var state = dir.Sub("state");
        var lastGood = Save(dir, "// last good");
        PolicyMarkers.Open(state).Promote(lastGood);
        for (int death = 1; death <= 2 * MarkerRules.CrashesToQuarantine; death++)
        {
            var source = Save(dir, $"// new source {death}");
            HostThatDiesCompiling(state, lastGood.Hash, source.Directory, new Dying(state, lastGood.Hash));
        }
        var after = PolicyMarkers.Open(state);
        Assert.Equal(lastGood.Hash, after.State.LastGood);
        Assert.DoesNotContain(lastGood.Hash, after.State.Quarantined);
        Assert.False(after.State.Crashes.ContainsKey(lastGood.Hash));
        Assert.NotNull(after.LastGoodSource());
    }

    /// <summary>
    /// CX3-8: the last good one, built again from its copy (the cache lost it), compiles with its
    /// compile marked too, and a host that dies in it counts nothing (as J-5860's compile while
    /// the built-in runs): the last good one is not put aside for its compiles.
    /// </summary>
    [Fact]
    public void TheLastGoodsCompileCountsNoDeath()
    {
        using var dir = new TempDir();
        var state = dir.Sub("state");
        var lastGood = Save(dir, "// last good");
        PolicyMarkers.Open(state).Promote(lastGood);
        var builder = new Dying(state, cachedHash: null);
        HostThatDiesCompiling(state, lastGood.Hash, lastGood.Directory, builder);
        Assert.Equal([lastGood.Hash], builder.Built);
        Assert.Equal([lastGood.Hash], builder.CompilingOnTheDisk);
        Assert.Equal(0, PolicyMarkers.Open(state).State.Crashes.GetValueOrDefault(lastGood.Hash));
    }

    /// <summary>
    /// CX3-8: while the cached last good one runs, the warm-up compiles that same source: a host
    /// that dies in that compile, three times over on the same state, keeps the last good one and
    /// its copy.
    /// </summary>
    [Fact]
    public async Task DeathsInTheLastGoodsWarmUpDoNotPutItAside()
    {
        using var dir = new TempDir();
        var state = dir.Sub("state");
        var lastGood = Save(dir, "// last good, cached, and the warm-up dies on it");
        PolicyMarkers.Open(state).Promote(lastGood);
        for (int death = 1; death <= MarkerRules.CrashesToQuarantine; death++)
        {
            var markers = PolicyMarkers.Open(state);
            markers.Activated(lastGood.Hash, trusted: true);
            var builder = new DyingWarmUp(state);
            _ = new GenerationFeed(builder, markers, lastGood.Directory, new StringWriter(), "koke-policy-test")
                .WatchAsync(_ => { }, CancellationToken.None, TimeSpan.FromMilliseconds(50));
            var clock = System.Diagnostics.Stopwatch.StartNew();
            while (clock.Elapsed < TimeSpan.FromSeconds(10))
            {
                lock (builder.CompilingOnTheDisk) if (builder.CompilingOnTheDisk.Count > 0) break;
                await Task.Delay(10);
            }
            lock (builder.CompilingOnTheDisk) Assert.Equal([lastGood.Hash], builder.CompilingOnTheDisk);
        }
        var after = PolicyMarkers.Open(state);
        Assert.Equal(lastGood.Hash, after.State.LastGood);
        Assert.DoesNotContain(lastGood.Hash, after.State.Quarantined);
        Assert.Empty(after.State.Crashes);
        Assert.NotNull(after.LastGoodSource());
    }

    /// <summary>
    /// J-5859: the start keeps the crash counts of the sources the host may still compile (the
    /// source as it is now, the last good one) and drops the others', which no promotion or
    /// quarantine would ever remove.
    /// </summary>
    [Fact]
    public async Task TheStartDropsTheCrashCountsOfSourcesItWillNotCompileAgain()
    {
        using var dir = new TempDir();
        var state = dir.Sub("state");
        var lastGood = Save(dir, "// last good");
        PolicyMarkers.Open(state).Promote(lastGood);
        var current = Save(dir, "// as it is now");
        string gone = new('e', 64), goneToo = new('d', 64);
        File.AppendAllText(Path.Combine(state, "state"),
            $"crashes {gone} 2\ncrashes {current.Hash} 1\ncrashes {lastGood.Hash} 2\ncrashes {goneToo} 1\n");
        var markers = PolicyMarkers.Open(state);
        Assert.Equal(4, markers.State.Crashes.Count);
        await new GenerationFeed(new Builder(), markers, current.Directory, new StringWriter(), "koke-policy-test").RunAsync(_ => { }, CancellationToken.None);
        string[] kept = [.. new[] { $"{current.Hash} 1", $"{lastGood.Hash} 2" }.Order(StringComparer.Ordinal)];
        Assert.Equal(kept, markers.State.Crashes.Select(c => $"{c.Key} {c.Value}").Order(StringComparer.Ordinal));
        Assert.Equal(kept, MarkerFile.Read(state).Crashes.Select(c => $"{c.Key} {c.Value}").Order(StringComparer.Ordinal));
    }

    /// <summary>A compile that ends, built or not, ends its trial: the host lived through it.</summary>
    [Fact]
    public async Task ACompileThatEndsEndsItsTrial()
    {
        using var dir = new TempDir();
        var state = dir.Sub("state");
        var markers = PolicyMarkers.Open(state);
        var builder = new Builder();
        var broken = Save(dir, "// BROKEN");
        await new GenerationFeed(builder, markers, broken.Directory, new StringWriter(), "koke-policy-test").RunAsync(_ => { }, CancellationToken.None);
        Assert.Null(MarkerFile.Read(state).Compiling);
        var good = Save(dir, "// good");
        await new GenerationFeed(builder, markers, good.Directory, new StringWriter(), "koke-policy-test").RunAsync(_ => { }, CancellationToken.None);
        Assert.Null(MarkerFile.Read(state).Compiling);
        Assert.Equal([broken.Hash, good.Hash], builder.Built);
        Assert.Empty(PolicyMarkers.Open(state).State.Crashes);
    }

    /// <summary>A builder whose cache holds every source and whose warm-up compile kills the host (it never ends).</summary>
    sealed class DyingWarmUp(string state) : IGenerationSource
    {
        public List<string?> CompilingOnTheDisk { get; } = [];

        public PolicyImage? Cached(SourceSet source) => new(source, [1]);

        public Task<GenerationBuild> BuildAsync(SourceSet source, CancellationToken ct = default) =>
            Task.FromResult(new GenerationBuild(source, new PolicyImage(source, [1]), []));

        public Task<GenerationBuild> RebuildAsync(SourceSet source, CancellationToken ct = default) => BuildAsync(source, ct);

        public Task WarmUpAsync(SourceSet source, CancellationToken ct = default)
        {
            lock (CompilingOnTheDisk) CompilingOnTheDisk.Add(MarkerFile.Read(state).Compiling);
            return new TaskCompletionSource().Task;
        }
    }

    /// <summary>
    /// The warm-up's compile of a source not trusted yet is on trial too: a host that dies in it
    /// counts the end against that source, not against the last good one that runs.
    /// </summary>
    [Fact]
    public async Task ADeathInTheWarmUpsCompileCountsAgainstItsSource()
    {
        using var dir = new TempDir();
        var state = dir.Sub("state");
        var lastGood = Save(dir, "// last good");
        PolicyMarkers.Open(state).Promote(lastGood);
        var current = Save(dir, "// new, cached, and the warm-up dies on it");
        var markers = PolicyMarkers.Open(state);
        markers.Activated(lastGood.Hash, trusted: true);
        var builder = new DyingWarmUp(state);
        _ = new GenerationFeed(builder, markers, current.Directory, new StringWriter(), "koke-policy-test")
            .WatchAsync(_ => { }, CancellationToken.None, TimeSpan.FromMilliseconds(50));
        var clock = System.Diagnostics.Stopwatch.StartNew();
        while (clock.Elapsed < TimeSpan.FromSeconds(10))
        {
            lock (builder.CompilingOnTheDisk) if (builder.CompilingOnTheDisk.Count > 0) break;
            await Task.Delay(10);
        }
        lock (builder.CompilingOnTheDisk) Assert.Equal([current.Hash], builder.CompilingOnTheDisk);
        var next = PolicyMarkers.Open(state);
        Assert.Equal(1, next.State.Crashes.GetValueOrDefault(current.Hash));
        Assert.False(next.State.Crashes.ContainsKey(lastGood.Hash));
        Assert.Equal(lastGood.Hash, next.State.LastGood);
    }

    /// <summary>
    /// J-5966: the warm-up waits for the generation that runs to prove itself (the gate the
    /// session gives, <see cref="GenerationalPolicy.RunningProven"/>): nothing compiles before.
    /// </summary>
    [Fact]
    public async Task TheWarmUpWaitsForTheRunningGenerationsTrial()
    {
        using var dir = new TempDir();
        var state = dir.Sub("state");
        var lastGood = Save(dir, "// last good, cached");
        PolicyMarkers.Open(state).Promote(lastGood);
        var markers = PolicyMarkers.Open(state);
        markers.Activated(lastGood.Hash, trusted: true);
        var builder = new Dying(state, lastGood.Hash);
        var proven = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        using var stop = new CancellationTokenSource();
        var watching = new GenerationFeed(builder, markers, lastGood.Directory, new StringWriter(), "koke-policy-test", runningProven: proven.Task)
            .WatchAsync(_ => { }, stop.Token, TimeSpan.FromMilliseconds(50));
        await Task.Delay(300);
        Assert.Empty(builder.WarmedUp);
        proven.SetResult();
        var clock = System.Diagnostics.Stopwatch.StartNew();
        while (builder.WarmedUp.Count == 0 && clock.Elapsed < TimeSpan.FromSeconds(10)) await Task.Delay(10);
        stop.Cancel();
        await watching;
        Assert.Equal([lastGood.Hash], builder.WarmedUp);
    }

    /// <summary>
    /// J-5966: a save while the generation that runs has not proven itself yet is built at once
    /// (its build warms the compiler: no warm-up follows); the wait holds back the warm-up alone.
    /// </summary>
    [Fact]
    public async Task ASaveBeforeTheRunningGenerationProvesItselfIsBuilt()
    {
        using var dir = new TempDir();
        var state = dir.Sub("state");
        var markers = PolicyMarkers.Open(state);
        var source = Save(dir, "// first");
        var builder = new Builder();
        var never = new TaskCompletionSource().Task;
        using var stop = new CancellationTokenSource();
        var offered = new System.Collections.Concurrent.ConcurrentQueue<string>();
        var watching = new GenerationFeed(builder, markers, source.Directory, new StringWriter(), "koke-policy-test", runningProven: never)
            .WatchAsync(image => offered.Enqueue(image.Source.Hash), stop.Token, TimeSpan.FromMilliseconds(50));
        var clock = System.Diagnostics.Stopwatch.StartNew();
        while (offered.IsEmpty && clock.Elapsed < TimeSpan.FromSeconds(10)) await Task.Delay(10);
        File.WriteAllText(Path.Combine(source.Directory, source.Files.Single().Name), "// saved");
        var saved = SourceSet.Read(source.Directory).Hash;
        while (!offered.Contains(saved) && clock.Elapsed < TimeSpan.FromSeconds(10)) await Task.Delay(10);
        stop.Cancel();
        await watching;
        Assert.Contains(saved, offered);
        Assert.Equal(0, builder.WarmedUp);
    }

    /// <summary>
    /// J-5966: while the warm-up waits for the cached last good one to prove itself, nothing
    /// compiles: a host that dies then counts the end against the last good one, as it did
    /// before the warm-up's compile was marked (put aside at the third).
    /// </summary>
    [Fact]
    public async Task ADeathBeforeTheWarmUpCountsAgainstTheLastGood()
    {
        using var dir = new TempDir();
        var state = dir.Sub("state");
        var lastGood = Save(dir, "// last good, cached, and it kills the host as it runs");
        PolicyMarkers.Open(state).Promote(lastGood);
        for (int death = 1; death <= MarkerRules.CrashesToQuarantine; death++)
        {
            var markers = PolicyMarkers.Open(state);
            markers.Activated(lastGood.Hash, trusted: true);
            var builder = new DyingWarmUp(state);
            var never = new TaskCompletionSource().Task;
            _ = new GenerationFeed(builder, markers, lastGood.Directory, new StringWriter(), "koke-policy-test", runningProven: never)
                .WatchAsync(_ => { }, CancellationToken.None, TimeSpan.FromMilliseconds(50));
            await Task.Delay(200);
            lock (builder.CompilingOnTheDisk) Assert.Empty(builder.CompilingOnTheDisk);
            Assert.Null(MarkerFile.Read(state).Compiling);
        }
        var after = PolicyMarkers.Open(state);
        Assert.Contains(lastGood.Hash, after.State.Quarantined);
        Assert.Null(after.State.LastGood);
    }
}
