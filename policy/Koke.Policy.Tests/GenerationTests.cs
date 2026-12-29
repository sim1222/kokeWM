// SPDX-License-Identifier: GPL-3.0-or-later
using System.Runtime.CompilerServices;
using Koke.Policy.Compiler;
using Koke.Policy.Host;
using Koke.Policy.Wire.V1;
using Sdk = Koke.Policy.Sdk;

namespace Koke.Policy.Tests;

/// <summary>The sample sources compiled once for the generation tests.</summary>
public sealed class SampleImages : IDisposable
{
    readonly TempDir _dir = new();
    readonly PolicyCompiler _compiler = new(ReferenceSet.Load(TextWriter.Null), GeneratorSet.Load());
    readonly Dictionary<string, PolicyImage> _images = [];

    internal PolicyImage Of(string name)
    {
        lock (_images)
        {
            if (_images.TryGetValue(name, out var image)) return image;
            var source = Samples.Source(_dir, name);
            var result = _compiler.CompileAsync(source).GetAwaiter().GetResult();
            image = new PolicyImage(source, result.Assembly ?? throw new InvalidOperationException(string.Join('\n', result.Diagnostics)));
            _images[name] = image;
            return image;
        }
    }

    public void Dispose()
    {
        _compiler.Dispose();
        _dir.Dispose();
    }
}

/// <summary>A clock the tests move by hand.</summary>
sealed class ManualClock : TimeProvider
{
    long _ticks;

    public override long TimestampFrequency => TimeSpan.TicksPerSecond;

    public override long GetTimestamp() => _ticks;

    public void Advance(TimeSpan by) => _ticks += by.Ticks;
}

/// <summary>
/// The generations of a policy's source (m3-plan 3.29, H1 and H3): each in a collectible
/// context, swapped in between messages with its bindings always declared, its callbacks marked
/// with its number, each call contained, tried before it is trusted, and let go.
/// </summary>
public class GenerationTests(SampleImages images) : IClassFixture<SampleImages>
{
    const string Name = "koke-policy-test";

    /// <summary>The built-in policy of these tests: binds Mod+B to a callback that spawns <c>builtin</c>.</summary>
    static Sdk.IPolicy Builtin(Sdk.PolicyContext context) =>
        new Sdk.PolicyBuilder().Bind("Mod+B", c => c.Spawn("builtin")).Build();

    // The test host's own memory is no limit here, unless a test says so.
    static GenerationalPolicy Serving(PolicyMarkers? markers = null, TimeProvider? clock = null, TextWriter? log = null, long memoryLimit = long.MaxValue, Watchdog? watchdog = null) =>
        new(Builtin, new GenerationLoader(), markers, clock ?? new ManualClock(), log ?? TextWriter.Null, Name, memoryLimit, watchdog);

    // The disk has the promotion under way, and the session's next message finds it.
    static async Task PromotedAsync(GenerationalPolicy policy)
    {
        await policy.Promoting.WaitAsync(TimeSpan.FromMinutes(1));
        policy.Tick();
    }

    // A watchdog on the real clock with a short limit, whose hangs go into `hung`.
    static Watchdog Watching(System.Collections.Concurrent.ConcurrentQueue<string> hung)
    {
        var watchdog = new Watchdog(TimeProvider.System, hung.Enqueue, TimeSpan.FromMilliseconds(50));
        watchdog.Start(TimeSpan.FromMilliseconds(5));
        return watchdog;
    }

    /// <summary>H4: a call of a source's generation that runs past the watchdog's limit is a hang of that source.</summary>
    [Fact]
    public void ADecisionOfASourceThatRunsPastTheLimitIsCaught()
    {
        var hung = new System.Collections.Concurrent.ConcurrentQueue<string>();
        using var watchdog = Watching(hung);
        var policy = Serving(watchdog: watchdog);
        policy.Start(1, images.Of("Sleeps"));
        Assert.Empty(hung);
        policy.Decide(Manage(1));
        Assert.Equal([images.Of("Sleeps").Source.Hash], hung);
        Assert.Null(watchdog.InFlight);
    }

    /// <summary>The built-in policy is trusted, and nothing can put it aside: it is not watched.</summary>
    [Fact]
    public void TheBuiltInPolicyIsNotWatched()
    {
        var hung = new System.Collections.Concurrent.ConcurrentQueue<string>();
        using var watchdog = Watching(hung);
        var policy = new GenerationalPolicy(_ => new SlowPolicy(), new GenerationLoader(), null, new ManualClock(), TextWriter.Null, Name, long.MaxValue, watchdog);
        policy.Start(1, null);
        policy.Decide(Manage(1));
        Assert.Empty(hung);
    }

    /// <summary>
    /// J-338: a source's entry and opening may take longer than a decision may (a cold start under
    /// a login's load): below the start's limit they are no hang.
    /// </summary>
    [Fact]
    public void AStartSlowerThanADecisionIsNoHang()
    {
        var hung = new System.Collections.Concurrent.ConcurrentQueue<string>();
        using var watchdog = new Watchdog(TimeProvider.System, hung.Enqueue, TimeSpan.FromMilliseconds(50), TimeSpan.FromSeconds(5));
        watchdog.Start(TimeSpan.FromMilliseconds(5));
        var policy = Serving(watchdog: watchdog);
        policy.Start(1, images.Of("StartsSlowly"));
        Assert.Empty(hung);
        Assert.Equal(images.Of("StartsSlowly").Source.Hash, policy.Active?.Hash);
    }

    /// <summary>
    /// CX18-1: an entry that compiles GLSL past the start's limit is the SDK's clean LimitHit
    /// within the time the start has left: the source does not load (the one that runs goes on),
    /// and the watchdog does not take it for a hang (which puts the source aside and ends the host).
    /// </summary>
    [Fact]
    public void AnEntryWhoseGlslRunsPastTheStartsLimitDoesNotLoadAndIsNoHang()
    {
        var hung = new System.Collections.Concurrent.ConcurrentQueue<string>();
        using var watchdog = new Watchdog(TimeProvider.System, hung.Enqueue, TimeSpan.FromMilliseconds(50), TimeSpan.FromMilliseconds(1500));
        watchdog.Start(TimeSpan.FromMilliseconds(5));
        var log = new StringWriter();
        var policy = Serving(log: log, watchdog: watchdog);
        policy.Start(1, null);
        var sample = images.Of("CompilesGlslAsItStarts");
        var slow = new Sdk.Shaders.GlslCompiler(Shaders.GlslCompilerTests.FakeGlslc("start-slow", "cat >/dev/null; sleep 2"), "prlimit");
        using (Sdk.Shaders.GlslCompiler.InUse(slow))
            Assert.Empty(policy.Swap(sample));
        Assert.Empty(hung);
        Assert.Contains("does not load", log.ToString());
        Assert.Contains("GlslCompileException", log.ToString());
        Assert.Equal(Generation.Builtin, policy.Active?.Hash);
    }

    sealed class SlowPolicy : Sdk.IPolicy
    {
        public Sdk.Decision Decide(Sdk.World world, Sdk.Request request)
        {
            Thread.Sleep(200);
            return new Sdk.Decision(new Sdk.Reply.Allow(true), []);
        }

        public IReadOnlyList<Sdk.Command> Notify(Sdk.World world, Sdk.Event e) => [];

        public IReadOnlyList<Sdk.Command> Connected() => [];
    }

    static Request Manage(ulong seq) =>
        new() { Seq = seq, BudgetMs = 100, Manage = new Manage { Id = new PolicyWindowId { Index = 1 }, Hints = new ManageHints() } };

    static Request Binding(ulong seq, uint callback) =>
        new() { Seq = seq, BudgetMs = 50, Binding = new Binding { Callback = new CallbackId { Value = callback } } };

    static FromPolicy Nothing(ulong seq) => new() { Answer = new Answer { Seq = seq, Reply = new Reply { Commands = new Commands() } } };

    // The bindings `frames` declare, by keys, with their callbacks.
    static List<(string Keys, uint? Callback)> Declared(IEnumerable<FromPolicy> frames) =>
        [.. frames.Where(f => f.MsgCase == FromPolicy.MsgOneofCase.Commands)
            .SelectMany(f => f.Commands.Commands_)
            .Where(c => c.KindCase == Command.KindOneofCase.SetBindings)
            .SelectMany(c => c.SetBindings.Bindings)
            .Select(b => (b.Spec, b.Action?.Callback?.Value))];

    static int SetBindingsIn(IEnumerable<FromPolicy> frames) =>
        frames.Where(f => f.MsgCase == FromPolicy.MsgOneofCase.Commands)
            .SelectMany(f => f.Commands.Commands_)
            .Count(c => c.KindCase == Command.KindOneofCase.SetBindings);

    [Fact]
    public void TheFirstGenerationDeclaresItsBindingsAsItsPolicyDoes()
    {
        Assert.Equal([("Mod+1", 0x0_0001u), ("Mod+2", 0x0_0002u)], Declared(Serving().Start(1, images.Of("Binds"))));
        Assert.Empty(Serving().Start(1, images.Of("BindsNothing")));
    }

    [Fact]
    public void TheBuiltInPolicyRunsWhenNoGenerationIsOffered()
    {
        var policy = Serving();
        Assert.Equal([("Mod+B", 0x0_0001u)], Declared(policy.Start(1, null)));
        Assert.Equal(Generation.Builtin, policy.Active?.Hash);
    }

    /// <summary>A swap declares the new generation's bindings in place of the old ones, none when it binds none (stage 1).</summary>
    [Fact]
    public void ASwapAlwaysDeclaresTheNewGenerationsBindingsEvenNone()
    {
        var policy = Serving();
        policy.Start(1, null);
        var frames = policy.Swap(images.Of("BindsNothing"));
        Assert.Equal([new FromPolicy { Commands = new Commands { Commands_ = { new Command { SetBindings = new SetBindings() } } } }], frames);
    }

    [Fact]
    public void EachGenerationsCallbacksCarryItsNumber()
    {
        var policy = Serving();
        Assert.Equal([("Mod+1", 0x0_0001u), ("Mod+2", 0x0_0002u)], Declared(policy.Start(1, images.Of("Binds"))));
        Assert.Equal([("Mod+1", 0x1_0001u), ("Mod+2", 0x1_0002u)], Declared(policy.Swap(images.Of("Binds"))));
    }

    /// <summary>A press kokeWM sent for the generation before a swap runs nothing of the new one.</summary>
    [Fact]
    public void APressMadeForAnotherGenerationIsAnsweredWithNothing()
    {
        var policy = Serving();
        policy.Start(1, images.Of("Binds"));
        policy.Swap(images.Of("Binds"));
        Assert.Equal([Nothing(7)], policy.Decide(Binding(7, 0x0_0001)));
        var answer = Assert.Single(policy.Decide(Binding(8, 0x1_0002))).Answer;
        Assert.Equal("two", answer.Reply.Commands.Commands_.Single().Spawn.Argv.Single());
    }

    [Fact]
    public void AGenerationWithACallbackOverTheLimitDoesNotLoad()
    {
        var log = new StringWriter();
        var policy = Serving(log: log);
        policy.Start(1, null);
        var builtin = policy.Active;
        Assert.Empty(policy.Swap(images.Of("TooManyCallbacks")));
        Assert.Same(builtin, policy.Active);
        Assert.Contains("callback 65536", log.ToString());
    }

    /// <summary>
    /// An image that does not become a generation (its entry throws, it has none, or one the host
    /// cannot call) leaves the one that runs (C5-02: an entry that cannot be bound took the host down).
    /// </summary>
    [Theory]
    [InlineData("ThrowsAsItStarts", "the sample throws as it starts")]
    [InlineData("NoEntry", "0 [PolicyEntry] methods")]
    [InlineData("GenericEntry", "is generic")]
    [InlineData("GenericTypeEntry", "is generic")]
    [InlineData("StructEntry", "returns a value type")]
    public void AGenerationThatDoesNotStartLeavesTheOneThatRuns(string sample, string said)
    {
        var log = new StringWriter();
        var policy = Serving(log: log);
        policy.Start(1, images.Of("Binds"));
        var running = policy.Active;
        Assert.Empty(policy.Swap(images.Of(sample)));
        Assert.Same(running, policy.Active);
        Assert.Contains(said, log.ToString());
    }

    /// <summary>An image that is no assembly leaves the one that runs (C5-02).</summary>
    [Fact]
    public void AnImageThatIsNoAssemblyLeavesTheOneThatRuns()
    {
        var log = new StringWriter();
        var policy = Serving(log: log);
        policy.Start(1, images.Of("Binds"));
        var running = policy.Active;
        Assert.Empty(policy.Swap(new PolicyImage(images.Of("BindsNothing").Source, [1, 2, 3])));
        Assert.Same(running, policy.Active);
        Assert.Contains("could not be loaded", log.ToString());
    }

    /// <summary>A session goes on, answering, after a generation it was offered did not load (C5-02).</summary>
    [Fact]
    public async Task ASessionGoesOnAfterAGenerationThatDoesNotLoad()
    {
        var policy = Serving();
        var input = FrameBytes.Of(new ToPolicy { Welcome = new Welcome { ProtocolVersion = 1 } }, new ToPolicy { Ping = new Ping { Nonce = 5 } });
        var output = new MemoryStream();
        var session = new PolicySession(new MemoryStream(input), output, policy, Name, new ProtocolVersions(1, 3));
        session.Offer(images.Of("Binds"));
        session.Offer(images.Of("GenericEntry"));
        session.Offer(new PolicyImage(images.Of("BindsNothing").Source, [1, 2, 3]));
        Assert.Equal(SessionEnd.Closed, await session.RunAsync());
        var frames = await FrameBytes.ReadAll(output.ToArray(), FromPolicy.Parser);
        Assert.Equal(5UL, frames.Last().Pong?.Nonce);
        Assert.Equal(images.Of("Binds").Source.Hash, policy.Active?.Hash);
    }

    /// <summary>A call that throws is answered with nothing, and logged with the source's line (its PDB is in the image).</summary>
    [Fact]
    public void APolicyThatThrowsIsAnsweredWithNothingAndLoggedWithItsLine()
    {
        var log = new StringWriter();
        var policy = Serving(log: log);
        policy.Start(1, images.Of("Throws"));
        Assert.Equal([Nothing(3)], policy.Decide(Manage(3)));
        Assert.Empty(policy.Notify(new Event { ModifiersReleased = new Empty() }));
        Assert.Contains("the sample throws in Decide", log.ToString());
        Assert.Contains("Throws.cs:line ", log.ToString());
    }

    /// <summary>
    /// A generation on trial that throws three times in a row gives way to the trusted one that
    /// ran before it, whose bindings are declared again, and its source is put aside.
    /// </summary>
    [Fact]
    public void AGenerationOnTrialThatThrowsThreeTimesGivesWayToTheOneBefore()
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        markers.Promote(images.Of("Binds").Source);
        var policy = Serving(markers);
        policy.Start(1, images.Of("Binds"));
        var trusted = policy.Active;
        policy.Swap(images.Of("Throws"));
        Assert.Equal([Nothing(1)], policy.Decide(Manage(1)));
        Assert.Equal([Nothing(2)], policy.Decide(Manage(2)));
        var third = policy.Decide(Manage(3));
        Assert.Equal(Nothing(3), third[0]);
        Assert.Equal([("Mod+1", 0x0_0001u), ("Mod+2", 0x0_0002u)], Declared(third));
        Assert.Same(trusted, policy.Active);
        Assert.Contains(images.Of("Throws").Source.Hash, markers.State.Quarantined);
        Assert.Null(markers.State.Pending);
    }

    [Fact]
    public void ATrustedGenerationThatThrowsThreeTimesGivesWayToTheBuiltIn()
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        markers.Promote(images.Of("Throws").Source);
        var policy = Serving(markers);
        policy.Start(1, images.Of("Throws"));
        policy.Notify(new Event { ModifiersReleased = new Empty() });
        policy.Notify(new Event { ModifiersReleased = new Empty() });
        var third = policy.Notify(new Event { ModifiersReleased = new Empty() });
        Assert.Equal([("Mod+B", (uint)(policy.Active!.Number << 16 | 1))], Declared(third));
        Assert.Equal(Generation.Builtin, policy.Active.Hash);
        Assert.DoesNotContain(images.Of("Throws").Source.Hash, markers.State.Quarantined);
    }

    /// <summary>Only throws in a row count: a call that answers ends the run.</summary>
    [Fact]
    public void ACallThatAnswersEndsTheRunOfThrows()
    {
        var policy = Serving();
        policy.Start(1, images.Of("ThrowsOnBindings"));
        var running = policy.Active;
        for (int i = 0; i < 3; i++)
        {
            Assert.Equal([Nothing(1)], policy.Decide(Binding(1, 0x0_0001)));
            Assert.Equal([Nothing(2)], policy.Decide(Binding(2, 0x0_0001)));
            Assert.Equal(Reply.KindOneofCase.Manage, Assert.Single(policy.Decide(Manage(3))).Answer.Reply.KindCase);
        }
        Assert.Same(running, policy.Active);
        policy.Decide(Binding(4, 0x0_0001));
        policy.Decide(Binding(5, 0x0_0001));
        policy.Decide(Binding(6, 0x0_0001));
        Assert.Equal(Generation.Builtin, policy.Active?.Hash);
    }

    /// <summary>
    /// A source on trial is pending from before its generation is built, and the running marker
    /// names it once it runs; it is the last good one once its generation has run ten seconds and
    /// answered a request (m3-plan 3.29).
    /// </summary>
    [Fact]
    public async Task ATrialIsNotTrustedBeforeItAnsweredARequest()
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        var clock = new ManualClock();
        var policy = Serving(markers, clock);
        policy.Start(1, null);
        var binds = images.Of("Binds");
        policy.Swap(binds);
        Assert.Equal(binds.Source.Hash, markers.State.Pending);
        Assert.Equal(binds.Source.Hash, markers.State.Running);

        clock.Advance(TimeSpan.FromSeconds(11));
        policy.Tick();
        Assert.Null(markers.State.LastGood);
        policy.Decide(Manage(1));
        await PromotedAsync(policy);
        Assert.Equal(binds.Source.Hash, markers.State.LastGood);
        Assert.Null(markers.State.Pending);
        Assert.Equal(binds.Source.Hash, markers.LastGoodSource()?.Hash);
    }

    [Fact]
    public async Task ATrialIsNotTrustedBeforeTenSeconds()
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        var clock = new ManualClock();
        var policy = Serving(markers, clock);
        policy.Start(1, null);
        policy.Swap(images.Of("Binds"));
        clock.Advance(TimeSpan.FromSeconds(5));
        policy.Decide(Manage(1));
        Assert.Null(markers.State.LastGood);
        clock.Advance(TimeSpan.FromSeconds(5));
        policy.Tick();
        await PromotedAsync(policy);
        Assert.Equal(images.Of("Binds").Source.Hash, markers.State.LastGood);
    }

    /// <summary>
    /// J-5966: the generation that runs proves itself as a trial does (ten seconds and an
    /// answered request) even when it is trusted (the last good one, cached): only then does the
    /// warm-up start (<see cref="GenerationFeed"/>). Before both, it has not.
    /// </summary>
    [Fact]
    public void TheRunningGenerationProvesItselfAsATrialDoes()
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        var trusted = images.Of("Binds");
        markers.Promote(trusted.Source);
        var clock = new ManualClock();
        var policy = Serving(markers, clock);
        policy.Start(1, trusted);
        Assert.Equal(trusted.Source.Hash, policy.Active?.Hash);
        clock.Advance(TimeSpan.FromSeconds(11));
        policy.Tick();
        Assert.False(policy.RunningProven.IsCompleted, "no request answered");

        var fresh = Serving(markers, clock);
        fresh.Start(1, trusted);
        fresh.Decide(Manage(1));
        clock.Advance(TimeSpan.FromSeconds(5));
        fresh.Tick();
        Assert.False(fresh.RunningProven.IsCompleted, "five seconds");
        clock.Advance(TimeSpan.FromSeconds(5));
        fresh.Tick();
        Assert.True(fresh.RunningProven.IsCompleted, "ten seconds and an answered request");

        policy.Decide(Manage(2));
        Assert.True(policy.RunningProven.IsCompleted, "the answer after the ten seconds");
    }

    /// <summary>
    /// J-5966: the built-in policy that serves while the last good one loads or builds does not
    /// prove a generation of the source: the warm-up would else start the moment the last good
    /// one runs (a cache miss builds it for more than ten seconds), and its death in its first
    /// seconds, while the warm-up compiles it, would count against nothing. The last good one
    /// swapped in proves itself from its own start.
    /// </summary>
    [Fact]
    public void TheBuiltInDoesNotProveTheRunningGeneration()
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        var trusted = images.Of("Binds");
        markers.Promote(trusted.Source);
        var clock = new ManualClock();
        var policy = Serving(markers, clock);
        policy.Start(1, null);
        policy.Decide(Manage(1));
        clock.Advance(TimeSpan.FromSeconds(11));
        policy.Decide(Manage(2));
        Assert.False(policy.RunningProven.IsCompleted, "the built-in ran ten seconds and answered");

        policy.Swap(trusted);
        policy.Decide(Manage(3));
        clock.Advance(TimeSpan.FromSeconds(5));
        policy.Tick();
        Assert.False(policy.RunningProven.IsCompleted, "the last good one ran five seconds");
        clock.Advance(TimeSpan.FromSeconds(5));
        policy.Tick();
        Assert.True(policy.RunningProven.IsCompleted, "the last good one proved itself");
    }

    /// <summary>
    /// CX6-2: a trial that passed is the last good one by the time the generation that runs
    /// proves itself, so the warm-up that waits for the proof (<see cref="GenerationFeed"/>)
    /// never compiles while the promotion is written: a death in it would else find the trial
    /// still pending and put it aside.
    /// </summary>
    [Fact]
    public async Task APassedTrialIsTheLastGoodOneWhenTheRunningGenerationProvesItself()
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        var clock = new ManualClock();
        var policy = Serving(markers, clock);
        policy.Start(1, null);
        var binds = images.Of("Binds");
        policy.Swap(binds);
        policy.Decide(Manage(1));
        (string? LastGood, string? Pending)? seen = null;
        var observed = policy.RunningProven.ContinueWith(
            _ => seen = (markers.State.LastGood, markers.State.Pending), TaskContinuationOptions.ExecuteSynchronously);
        clock.Advance(TimeSpan.FromSeconds(10));
        policy.Tick();
        await PromotedAsync(policy);
        await observed.WaitAsync(TimeSpan.FromSeconds(10));
        Assert.Equal((binds.Source.Hash, (string?)null), seen);
    }

    /// <summary>
    /// CX6-2 on a clock that moves while the generation is swapped in: it starts to run a little
    /// before its trial starts (the markers are written in between), and while it is on trial it
    /// does not prove itself, even when it has run its ten seconds and its trial has not yet.
    /// </summary>
    [Fact]
    public async Task AGenerationOnTrialProvesItselfOnlyOnceItIsTheLastGoodOne()
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        var clock = new StepClock();
        var policy = Serving(markers, clock);
        policy.Start(1, null);
        var binds = images.Of("Binds");
        // Each reading a tick later while it is swapped in: it runs from the first.
        long runsFrom = clock.GetTimestamp() + 1;
        clock.Step = TimeSpan.FromTicks(1);
        policy.Swap(binds);
        clock.Step = TimeSpan.Zero;
        policy.Decide(Manage(1));
        clock.Step = TimeSpan.FromTicks(runsFrom + TimeSpan.FromSeconds(10).Ticks - clock.GetTimestamp());
        clock.GetTimestamp();
        clock.Step = TimeSpan.Zero;
        policy.Tick();
        Assert.Equal(binds.Source.Hash, markers.State.Pending);
        Assert.False(policy.RunningProven.IsCompleted, "proven while its trial is pending");
        clock.Step = TimeSpan.FromSeconds(1);
        clock.GetTimestamp();
        clock.Step = TimeSpan.Zero;
        policy.Tick();
        await PromotedAsync(policy);
        Assert.Equal((binds.Source.Hash, (string?)null), (markers.State.LastGood, markers.State.Pending));
        Assert.True(policy.RunningProven.IsCompleted, "the trial passed");
    }

    [Fact]
    public void ATrustedGenerationIsNotOnTrial()
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        markers.Promote(images.Of("Binds").Source);
        var policy = Serving(markers);
        policy.Start(1, null);
        policy.Swap(images.Of("Binds"));
        Assert.Null(markers.State.Pending);
        Assert.Equal(images.Of("Binds").Source.Hash, markers.State.Running);
    }

    /// <summary>
    /// A source that does not start while another is on trial leaves that one pending, so that
    /// the host's end during its trial still puts it aside at the next start (C5-04).
    /// </summary>
    [Theory]
    [InlineData("ThrowsAsItStarts")]
    [InlineData("TooManyCallbacks")]
    public void ASourceThatDoesNotStartDuringATrialLeavesTheTrialPending(string sample)
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        var policy = Serving(markers);
        policy.Start(1, null);
        var tried = images.Of("Binds");
        policy.Swap(tried);
        Assert.Empty(policy.Swap(images.Of(sample)));
        Assert.Equal(tried.Source.Hash, policy.Active?.Hash);
        Assert.Equal(tried.Source.Hash, markers.State.Pending);
        Assert.Contains(tried.Source.Hash, PolicyMarkers.Open(dir.Sub("state")).State.Quarantined);
    }

    /// <summary>
    /// The last good source swapped in during a trial ends it: nothing is pending, and the host's
    /// end counts against the generation that runs, not the one let go.
    /// </summary>
    [Fact]
    public void TheLastGoodSwappedInDuringATrialEndsIt()
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        var trusted = images.Of("Binds");
        markers.Promote(trusted.Source);
        var policy = Serving(markers);
        policy.Start(1, null);
        policy.Swap(images.Of("BindsNothing"));
        policy.Swap(trusted);
        Assert.Null(markers.State.Pending);
        var next = PolicyMarkers.Open(dir.Sub("state")).State;
        Assert.DoesNotContain(images.Of("BindsNothing").Source.Hash, next.Quarantined);
        Assert.Equal(1, next.Crashes.GetValueOrDefault(trusted.Source.Hash));
    }

    // Loads a generation of `image`, asks it once, and lets it go: in a method of its own, so
    // that nothing of this frame holds it (X4).
    [MethodImpl(MethodImplOptions.NoInlining)]
    static WeakReference LoadAskAndLetGo(PolicyImage image)
    {
        var generation = new GenerationLoader().Load(1, image, new Sdk.PolicyContext());
        generation.Policy.Decide(new Sdk.World(), new Sdk.Request.Manage(new Sdk.WindowId(1, 0), new Sdk.ManageHints()));
        return generation.Unload()!;
    }

    /// <summary>A generation let go is collected (m3-plan H3: a sample loaded, unloaded, and its weak reference dies).</summary>
    [Fact]
    public void AGenerationLetGoIsCollected()
    {
        var gone = LoadAskAndLetGo(images.Of("Binds"));
        for (int i = 0; gone.IsAlive && i < 10; i++)
        {
            GC.Collect();
            GC.WaitForPendingFinalizers();
        }
        Assert.False(gone.IsAlive);
    }

    // Loads generation `number` of `image` and lets it go, in a frame of its own (X4).
    [MethodImpl(MethodImplOptions.NoInlining)]
    static void LoadAndLetGo(GenerationLoader loader, int number, PolicyImage image) =>
        loader.Unload(loader.Load(number, image, new Sdk.PolicyContext()));

    /// <summary>
    /// The held are counted without the last generation let go, at every count: one collected
    /// meanwhile does not leave an older one that stays held uncounted in its place.
    /// </summary>
    [Fact]
    public void TheLastGenerationLetGoIsLeftOutOfEveryCount()
    {
        var loader = new GenerationLoader();
        LoadAndLetGo(loader, 1, images.Of("HoldsItself"));
        LoadAndLetGo(loader, 2, images.Of("Binds"));
        Assert.Equal(1, loader.Held(collect: true));
        Assert.Equal(1, loader.Held(collect: true));
    }

    /// <summary>Generations held after they were let go make the host ask to be restarted (exit 75); others do not.</summary>
    [Theory]
    [InlineData("Binds", false)]
    [InlineData("HoldsItself", true)]
    public void GenerationsHeldAfterTheyWereLetGoAskForARestart(string sample, bool restart)
    {
        var policy = Serving();
        policy.Start(1, null);
        for (int i = 0; i < GenerationalPolicy.HeldToRestart + 2; i++) policy.Swap(images.Of(sample));
        Assert.False(policy.RestartWanted);
        policy.Swap(images.Of(sample));
        Assert.Equal(restart, policy.RestartWanted);
    }

    // Tries to load generation `number` of `image`, which does not load, in a frame of its own (X4).
    [MethodImpl(MethodImplOptions.NoInlining)]
    static void FailToLoad(GenerationLoader loader, int number, PolicyImage image) =>
        Assert.Throws<GenerationLoadException>(() => loader.Load(number, image, new Sdk.PolicyContext()));

    /// <summary>
    /// A generation whose entry threw is let go and counted like any other: one that hooked
    /// itself into the runtime before it threw stays held (C5-03).
    /// </summary>
    [Theory]
    [InlineData("ThrowsAsItStarts", 0)]
    [InlineData("HoldsItselfAndThrows", 2)]
    public void AGenerationThatDidNotLoadCountsAsHeldWhileItIs(string sample, int held)
    {
        var loader = new GenerationLoader();
        for (int i = 1; i <= 3; i++) FailToLoad(loader, i, images.Of(sample));
        Assert.Equal(held, loader.Held(collect: true));
    }

    /// <summary>Generations held that never loaded make the host ask to be restarted too (C5-03).</summary>
    [Theory]
    [InlineData("ThrowsAsItStarts", false)]
    [InlineData("HoldsItselfAndThrows", true)]
    public void GenerationsHeldThatDidNotLoadAskForARestart(string sample, bool restart)
    {
        var policy = Serving();
        policy.Start(1, null);
        for (int i = 0; i < GenerationalPolicy.HeldToRestart + 3; i++) policy.Swap(images.Of(sample));
        Assert.Equal(restart, policy.RestartWanted);
    }

    /// <summary>A host grown past its memory limit (the compiler's caches grow with every compilation) asks to be restarted.</summary>
    [Fact]
    public void AHostGrownPastItsMemoryLimitAsksForARestart()
    {
        var log = new StringWriter();
        var policy = Serving(log: log, memoryLimit: 1 << 20);
        policy.Start(1, null);
        Assert.False(policy.RestartWanted);
        policy.Swap(images.Of("Binds"));
        Assert.True(policy.RestartWanted);
        Assert.Contains("asks to be restarted: it has grown to", log.ToString());
    }

    /// <summary>
    /// CP-M3-1b: a source whose generation takes the host past its memory limit as it is swapped
    /// in fails its trial: it is put aside (else every next host would swap it in and end again,
    /// until the supervisor gives up), and the host asks to be restarted.
    /// </summary>
    [Fact]
    public void ASourceThatTakesTheHostPastItsMemoryLimitIsPutAside()
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        var log = new StringWriter();
        var readings = new Queue<long>([100, 500]);
        var policy = new GenerationalPolicy(Builtin, new GenerationLoader(), markers, new ManualClock(), log, Name, memoryLimit: 300,
            workingSet: () => readings.Count > 1 ? readings.Dequeue() : readings.Peek());
        policy.Start(1, null);
        policy.Swap(images.Of("Binds"));
        Assert.True(policy.RestartWanted);
        Assert.Contains(images.Of("Binds").Source.Hash, markers.State.Quarantined);
        Assert.Null(markers.State.Pending);
        Assert.Contains("took the host past its memory limit", log.ToString());
    }

    /// <summary>A host that was past its limit before the swap (the compiler grew it) puts nothing aside.</summary>
    [Fact]
    public void AHostPastItsLimitBeforeASwapPutsNothingAside()
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        var policy = new GenerationalPolicy(Builtin, new GenerationLoader(), markers, new ManualClock(), TextWriter.Null, Name, memoryLimit: 300,
            workingSet: () => 500);
        policy.Start(1, null);
        policy.Swap(images.Of("Binds"));
        Assert.True(policy.RestartWanted);
        Assert.Empty(markers.State.Quarantined);
        Assert.Equal(images.Of("Binds").Source.Hash, markers.State.Pending);
    }

    // A policy whose working set reads `readings` in turn, then the last one for good.
    GenerationalPolicy Measured(PolicyMarkers markers, long[] readings, TextWriter? log = null, IPolicyReport? report = null)
    {
        var queue = new Queue<long>(readings);
        return new GenerationalPolicy(Builtin, new GenerationLoader(), markers, new ManualClock(), log ?? TextWriter.Null, Name, memoryLimit: 300,
            workingSet: () => queue.Count > 1 ? queue.Dequeue() : queue.Peek(), report: report);
    }

    /// <summary>
    /// CP-M3-1b's E3-01: a source that takes the host past its memory limit and then does not
    /// start (its entry or its opening throws) is put aside too, else every next host would try
    /// it and end again, until the supervisor gives up on the host.
    /// </summary>
    [Theory]
    [InlineData("ThrowsAsItStarts")]
    [InlineData("ThrowsAsItConnects")]
    public void ASourceThatTakesTheHostPastItsLimitAndDoesNotStartIsPutAside(string sample)
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        var heard = new HeardReport();
        var policy = Measured(markers, [100, 500], report: heard);
        policy.Start(1, null);
        var failing = images.Of(sample).Source.Hash;
        Assert.Empty(policy.Swap(images.Of(sample)));
        Assert.True(policy.RestartWanted);
        Assert.Contains(failing, markers.State.Quarantined);
        Assert.Null(markers.State.Pending);
        Assert.Equal(Generation.Builtin, policy.Active?.Hash);
        Assert.Contains("took the host past its memory limit", heard.Lines.Last());
    }

    /// <summary>E3-01: the source on trial while another did not start and was put aside stays on trial.</summary>
    [Fact]
    public void ASourcePutAsideAsItDidNotStartLeavesTheTrialPending()
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        var policy = Measured(markers, [100, 100, 100, 500]);
        policy.Start(1, null);
        var tried = images.Of("Binds").Source.Hash;
        policy.Swap(images.Of("Binds"));
        Assert.False(policy.RestartWanted);
        Assert.Empty(policy.Swap(images.Of("ThrowsAsItStarts")));
        Assert.True(policy.RestartWanted);
        Assert.Contains(images.Of("ThrowsAsItStarts").Source.Hash, markers.State.Quarantined);
        Assert.DoesNotContain(tried, markers.State.Quarantined);
        Assert.Equal(tried, markers.State.Pending);
        Assert.Equal(tried, policy.Active?.Hash);
    }

    /// <summary>
    /// CP-M3-1b's E3-02: the first generation, offered before Welcome, is held to the memory
    /// limit as a swapped one is: a source that takes the host past it is put aside, and the
    /// session ends for a restart.
    /// </summary>
    [Fact]
    public async Task AFirstGenerationThatTakesTheHostPastItsLimitIsPutAside()
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        var policy = Measured(markers, [100, 500]);
        var input = FrameBytes.Of(new ToPolicy { Welcome = new Welcome { ProtocolVersion = 1 } }, new ToPolicy { Ping = new Ping { Nonce = 1 } });
        var session = new PolicySession(new MemoryStream(input), new MemoryStream(), policy, Name, new ProtocolVersions(1, 3));
        session.Offer(images.Of("Binds"));
        Assert.Equal(SessionEnd.RestartWanted, await session.RunAsync());
        Assert.Contains(images.Of("Binds").Source.Hash, markers.State.Quarantined);
        Assert.Null(markers.State.Pending);
    }

    /// <summary>E3-02: the last good source that takes the host past its limit as it starts is not put aside (it is trusted).</summary>
    [Fact]
    public void TheLastGoodSourcePastTheLimitAsItStartsIsNotPutAside()
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        markers.Promote(images.Of("Binds").Source);
        var policy = Measured(markers, [100, 500]);
        policy.Start(1, images.Of("Binds"));
        Assert.True(policy.RestartWanted);
        Assert.Empty(markers.State.Quarantined);
        Assert.Equal(images.Of("Binds").Source.Hash, markers.State.LastGood);
    }

    /// <summary>
    /// CP-M3-1b's E3-05: a trial that becomes the last good one is said to the report (the status
    /// file's <c>on_trial</c> turns false).
    /// </summary>
    [Fact]
    public async Task ATrialThatBecomesTheLastGoodOneIsReported()
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        var clock = new ManualClock();
        var heard = new HeardReport();
        var policy = new GenerationalPolicy(Builtin, new GenerationLoader(), markers, clock, TextWriter.Null, Name, long.MaxValue, report: heard);
        policy.Start(1, null);
        var binds = images.Of("Binds").Source.Hash;
        policy.Swap(images.Of("Binds"));
        clock.Advance(TimeSpan.FromSeconds(11));
        policy.Decide(Manage(1));
        await PromotedAsync(policy);
        Assert.Equal(binds, markers.State.LastGood);
        Assert.Null(markers.State.Pending);
        Assert.Equal($"running 1 {binds} False", heard.Lines.Last());
    }

    /// <summary>
    /// CP-M3-1b's E3-03: walking the commands a source's call returned (its own list, which may
    /// hang) is watched as part of the call: with the start's limit for its opening commands.
    /// </summary>
    [Theory]
    [InlineData("Connected")]
    [InlineData("Notify")]
    [InlineData("Decide")]
    public void WalkingTheCommandsACallReturnedIsWatched(string call)
    {
        var hung = new System.Collections.Concurrent.ConcurrentQueue<string>();
        // The start's limit also watches the entry (Load and Create), so it is kept well above
        // what loading takes on a busy machine, and well below the walk's second.
        var startLimit = call == "Connected" ? TimeSpan.FromMilliseconds(400) : TimeSpan.FromSeconds(5);
        using var watchdog = new Watchdog(TimeProvider.System, hung.Enqueue, TimeSpan.FromMilliseconds(50), startLimit);
        watchdog.Start(TimeSpan.FromMilliseconds(5));
        var policy = Serving(watchdog: watchdog);
        var sample = images.Of("HangsInItsCommands");
        policy.Start(1, sample);
        if (call == "Notify") policy.Notify(new Event { ModifiersReleased = new Empty() });
        if (call == "Decide") policy.Decide(Manage(1));
        Assert.Equal([sample.Source.Hash], hung);
        Assert.Null(watchdog.InFlight);
    }

    /// <summary>What a report heard, a line each.</summary>
    sealed class HeardReport : IPolicyReport
    {
        public List<string> Lines { get; } = [];

        public void Running(int number, string hash, bool onTrial) => Lines.Add($"running {number} {hash} {onTrial}");

        public void Failed(string hash, string problem, IReadOnlyList<string> details) => Lines.Add($"failed {hash} {problem}");
    }

    /// <summary>
    /// H5: the report (the status file, the notifications) hears each generation that runs, on
    /// trial or not, and each source that does not become one, or fails its trial.
    /// </summary>
    [Fact]
    public void TheReportHearsWhatRunsAndWhatFails()
    {
        var heard = new HeardReport();
        var policy = new GenerationalPolicy(Builtin, new GenerationLoader(), null, new ManualClock(), TextWriter.Null, Name, report: heard);
        policy.Start(1, null);
        policy.Swap(images.Of("Binds"));
        policy.Swap(images.Of("ThrowsAsItStarts"));
        policy.Swap(images.Of("Throws"));
        for (int i = 0; i < GenerationalPolicy.ThrowsToFallBack; i++) policy.Decide(Manage((ulong)i + 1));
        string binds = images.Of("Binds").Source.Hash, throws = images.Of("Throws").Source.Hash;
        Assert.Equal([
            "running 0 builtin False",
            $"running 1 {binds} True",
            $"failed {images.Of("ThrowsAsItStarts").Source.Hash} does not load",
            $"running 3 {throws} True",
            $"failed {throws} failed its trial (it threw 3 times in a row) and is put aside",
            "running 0 builtin False",
        ], heard.Lines);
    }

    /// <summary>The session ends for a restart between messages, as soon as the policy wants one.</summary>
    [Fact]
    public async Task ASessionEndsForARestartWhenThePolicyWantsOne()
    {
        var policy = Serving();
        var input = FrameBytes.Of(new ToPolicy { Welcome = new Welcome { ProtocolVersion = 1 } }, new ToPolicy { Ping = new Ping { Nonce = 1 } });
        var session = new PolicySession(new MemoryStream(input), new MemoryStream(), policy, Name, new ProtocolVersions(1, 3));
        for (int i = 0; i < GenerationalPolicy.HeldToRestart + 4; i++) session.Offer(images.Of("HoldsItself"));
        Assert.Equal(SessionEnd.RestartWanted, await session.RunAsync());
        Assert.Equal(75, PolicyHost.ExitRestart);
    }

    /// <summary>The generations offered before Welcome: the first starts, the others are swapped in after it, in order.</summary>
    [Fact]
    public async Task TheGenerationsOfferedBeforeWelcomeStartInOrder()
    {
        var policy = Serving();
        var input = FrameBytes.Of(new ToPolicy { Welcome = new Welcome { ProtocolVersion = 1 } });
        var output = new MemoryStream();
        var session = new PolicySession(new MemoryStream(input), output, policy, Name, new ProtocolVersions(1, 3));
        session.Offer(images.Of("Binds"));
        session.Offer(images.Of("BindsNothing"));
        Assert.Equal(SessionEnd.Closed, await session.RunAsync());
        var frames = await FrameBytes.ReadAll(output.ToArray(), FromPolicy.Parser);
        Assert.Equal(2, SetBindingsIn(frames));
        Assert.Equal([("Mod+1", 0x0_0001u), ("Mod+2", 0x0_0002u)], Declared(frames));
        Assert.Equal(images.Of("BindsNothing").Source.Hash, policy.Active?.Hash);
    }

    sealed class Shows(Sdk.UiImage image) : Sdk.Decorations.DecorationComponent
    {
        protected override Sdk.Decorations.Node Build(Sdk.Decorations.DecorationState state) => new Sdk.Decorations.Column
        {
            Children = [new Sdk.Decorations.Sprite(image), new Sdk.Decorations.ClientArea()],
        };
    }

    // C5's verifier (J-4755): kokeWM evicts an image while a generation with no UI of its own
    // runs (it does not hear ImagesEvicted, or throws on it). The connection's UI forgets the
    // image all the same, so the next generation that shows it sends it again before naming it.
    [Fact]
    public void AnEvictionHeardWhileAGenerationWithoutUiRunsIsForgottenForTheNextThatShowsTheImage()
    {
        var image = Decorated.Image(7);
        var policy = new GenerationalPolicy(
            context => new Sdk.PolicyBuilder(context).Decorate(new Shows(image)).Build(),
            new GenerationLoader(), null, new ManualClock(), TextWriter.Null, Name, long.MaxValue);
        Assert.Contains(policy.Start(3, null), f => f.MsgCase == FromPolicy.MsgOneofCase.DeclareImage);
        policy.Swap(images.Of("Throws"));
        var evicted = new Event { ImagesEvicted = new ImagesEvicted { Keys = { Google.Protobuf.ByteString.CopyFrom(image.Key.Bytes.ToArray()) } } };
        Assert.Empty(policy.Notify(evicted));
        Assert.Equal([Nothing(1)], policy.Decide(Manage(1)));
        var back = policy.Decide(Manage(2));
        Assert.Equal(Nothing(2), back[0]);
        var sent = Assert.Single(back, f => f.MsgCase == FromPolicy.MsgOneofCase.DeclareImage);
        Assert.Equal(image.Key.Bytes, sent.DeclareImage.Key.ToByteArray());
    }
}
