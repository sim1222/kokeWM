// SPDX-License-Identifier: GPL-3.0-or-later
using System.Net.Sockets;
using Koke.Policy.Host;
using Koke.Policy.Wire;
using Koke.Policy.Wire.V1;
using Sdk = Koke.Policy.Sdk;

namespace Koke.Policy.Tests;

/// <summary>A disk whose durable writes of some paths wait until the test lets them through.</summary>
sealed class StalledDisk : IDisposable
{
    readonly ManualResetEventSlim _open = new();
    readonly TaskCompletionSource _reached = new(TaskCreationOptions.RunContinuationsAsynchronously);
    volatile Func<string, bool> _stalls = _ => false;

    /// <summary>The writes of the paths <paramref name="which"/> takes wait from now on.</summary>
    public void Stall(Func<string, bool> which) => _stalls = which;

    /// <summary>Completes once a write waits.</summary>
    public Task Reached => _reached.Task.WaitAsync(TimeSpan.FromMinutes(1));

    public void Release() => _open.Set();

    public void Write(string path, string text)
    {
        if (_stalls(path))
        {
            _reached.TrySetResult();
            _open.Wait();
        }
        MarkerFile.WriteDurably(path, text);
    }

    // Not disposed: a write may still wait on it.
    public void Dispose() => Release();
}

/// <summary>
/// The promotion of a source that passed its trial (ADR-023 decision 8) while the disk is slow:
/// the session answers meanwhile (issue #68).
/// </summary>
public class PromotionTests(SampleImages images) : IClassFixture<SampleImages>
{
    const string Name = "koke-policy-test";

    static Sdk.IPolicy Builtin(Sdk.PolicyContext context) => new Sdk.PolicyBuilder().Build();

    static GenerationalPolicy Serving(PolicyMarkers markers, TimeProvider clock, TextWriter? log = null) =>
        new(Builtin, new GenerationLoader(), markers, clock, log ?? TextWriter.Null, Name, long.MaxValue);

    static Request Manage(ulong seq) =>
        new() { Seq = seq, BudgetMs = 100, Manage = new Manage { Id = new PolicyWindowId { Index = 1 }, Hints = new ManageHints() } };

    /// <summary>
    /// Issue #68: a trial passes while the disk stalls, on the source's copy or on the markers.
    /// Pings and requests are still answered (kokeWM cuts a host that misses three deadlines in a
    /// row, and the next one would try the source again), and the trial goes on until the disk has it.
    /// </summary>
    [Theory]
    [InlineData(".cs")]
    [InlineData("state")]
    public async Task ASessionAnswersWhileAPromotionWaitsForTheDisk(string stalled)
    {
        using var dir = new TempDir();
        using var disk = new StalledDisk();
        var markers = PolicyMarkers.Open(dir.Sub("state"), disk.Write);
        var clock = new ManualClock();
        var policy = Serving(markers, clock);
        var (ours, theirs) = Native.SocketPair();
        using var stream = new NetworkStream(theirs, ownsSocket: true);
        using var kokeWm = new NetworkStream(ours, ownsSocket: true);
        var session = new PolicySession(stream, stream, policy, Name, new ProtocolVersions(1, 3));
        var binds = images.Of("Binds");
        session.Offer(binds);
        var running = Task.Run(() => session.RunAsync());
        var reader = new FrameReader(kokeWm);
        var writer = new FrameWriter(kokeWm);
        async Task<FromPolicy> Next()
        {
            using var late = new CancellationTokenSource(TimeSpan.FromSeconds(20));
            var body = await reader.ReadFrameAsync(late.Token);
            return FromPolicy.Parser.ParseFrom(Assert.NotNull(body).Span);
        }
        async Task Answers(ulong seq)
        {
            await writer.WriteFrameAsync(new ToPolicy { Request = Manage(seq) });
            Assert.Equal(seq, (await Next()).Answer?.Seq);
            await writer.WriteFrameAsync(new ToPolicy { Ping = new Ping { Nonce = seq } });
            Assert.Equal(seq, (await Next()).Pong?.Nonce);
        }

        Assert.NotNull((await Next()).Hello);
        await writer.WriteFrameAsync(new ToPolicy { Welcome = new Welcome { ProtocolVersion = 1 } });
        Assert.NotNull((await Next()).Commands);
        await Answers(1);
        disk.Stall(path => path.EndsWith(stalled, StringComparison.Ordinal));
        clock.Advance(GenerationalPolicy.TrialTime);
        await Answers(2);
        await disk.Reached;
        for (ulong seq = 3; seq <= 5; seq++) await Answers(seq);
        Assert.Equal((null, binds.Source.Hash), (markers.State.LastGood, markers.State.Pending));
        Assert.False(policy.RunningProven.IsCompleted, "proven before the disk has the promotion");

        disk.Release();
        for (ulong seq = 6; !policy.RunningProven.IsCompleted && seq < 1000; seq++)
        {
            await Answers(seq);
            await Task.Delay(10);
        }
        Assert.True(policy.RunningProven.IsCompleted, "the promotion ended");
        Assert.Equal((binds.Source.Hash, null), (markers.State.LastGood, markers.State.Pending));
        ours.Shutdown(SocketShutdown.Send);
        Assert.Equal(SessionEnd.Closed, await running.WaitAsync(TimeSpan.FromSeconds(10)));
    }

    // A host whose source `tried` ran its trial's ten seconds and answered, over `lastGood`, as the
    // disk stalls on the copy of `tried`: its promotion is under way.
    sealed class Promoting : IDisposable
    {
        readonly TempDir _dir = new();
        readonly StalledDisk _disk = new();

        public Promoting(PolicyImage lastGood, PolicyImage tried)
        {
            Markers = PolicyMarkers.Open(_dir.Sub("state"), _disk.Write);
            Markers.Promote(lastGood.Source);
            Policy = Serving(Markers, Clock, Log);
            Policy.Start(1, lastGood);
            Trusted = Policy.Active!;
            Policy.Swap(tried);
            Policy.Decide(Manage(1));
            _disk.Stall(path => path.Contains(tried.Source.Hash));
            Clock.Advance(GenerationalPolicy.TrialTime);
            Policy.Tick();
            Written = Policy.Promoting;
            Assert.False(Written.IsCompleted, "the promotion waits for the disk");
        }

        public ManualClock Clock { get; } = new();
        public StringWriter Log { get; } = new();
        public PolicyMarkers Markers { get; }
        public GenerationalPolicy Policy { get; }
        public Generation Trusted { get; }

        /// <summary>The first promotion's writes.</summary>
        public Task Written { get; }

        /// <summary>The disk goes on, and has all of the first promotion.</summary>
        public Task DiskGoesOnAsync()
        {
            _disk.Release();
            return Written.WaitAsync(TimeSpan.FromMinutes(1));
        }

        /// <summary>The markers as the next host finds them.</summary>
        public PolicyMarkers Next() => PolicyMarkers.Open(_dir.Sub("state"));

        // As many calls in a row of the policy that runs, each of which throws.
        public void Throw(int times)
        {
            uint callback = (uint)(Policy.Active!.Number << 16 | 1);
            for (ulong seq = 1; seq <= (ulong)times; seq++)
                Policy.Decide(new Request { Seq = seq, BudgetMs = 50, Binding = new Binding { Callback = new CallbackId { Value = callback } } });
        }

        public void Dispose()
        {
            _disk.Dispose();
            _dir.Dispose();
        }
    }

    /// <summary>
    /// A source that throws three times while its promotion waits for the disk failed its trial: it
    /// is put aside for good, and the last good one stays, its copy too.
    /// </summary>
    [Fact]
    public async Task ATrialThatFailsBeforeItsPromotionIsMadeStaysPutAside()
    {
        var (binds, throws) = (images.Of("Binds"), images.Of("ThrowsOnBindings"));
        using var host = new Promoting(binds, throws);
        host.Throw(GenerationalPolicy.ThrowsToFallBack);
        Assert.Same(host.Trusted, host.Policy.Active);
        await host.DiskGoesOnAsync();
        host.Policy.Tick();
        Assert.Contains(throws.Source.Hash, host.Markers.State.Quarantined);
        Assert.Equal(binds.Source.Hash, host.Markers.State.LastGood);
        Assert.Equal(binds.Source.Hash, host.Next().LastGoodSource()?.Hash);
    }

    /// <summary>
    /// A source whose promotion was made before the session heard of it is trusted: when it throws
    /// three times then, the built-in takes over and it is not put aside.
    /// </summary>
    [Fact]
    public async Task ASourceThatFailsOnceItsPromotionIsMadeIsNotPutAside()
    {
        var throws = images.Of("ThrowsOnBindings");
        using var host = new Promoting(images.Of("Binds"), throws);
        // The third finds the promotion made: no message came between that and it.
        host.Throw(GenerationalPolicy.ThrowsToFallBack - 1);
        await host.DiskGoesOnAsync();
        Assert.DoesNotContain("is the last good one", host.Log.ToString());
        host.Throw(1);
        Assert.Equal(Generation.Builtin, host.Policy.Active?.Hash);
        Assert.Empty(host.Markers.State.Quarantined);
        Assert.Equal(throws.Source.Hash, host.Markers.State.LastGood);
    }

    /// <summary>
    /// Another source saved while a promotion waits for the disk: the one before is not promoted
    /// any more, the new trial has its own ten seconds, and the last good one stays meanwhile.
    /// </summary>
    [Fact]
    public async Task ASourceSwappedInCallsThePromotionOff()
    {
        var (binds, nothing, throws) = (images.Of("Binds"), images.Of("BindsNothing"), images.Of("ThrowsOnBindings"));
        using var host = new Promoting(binds, throws);
        host.Policy.Swap(nothing);
        await host.DiskGoesOnAsync();
        host.Policy.Decide(Manage(2));
        Assert.Equal((binds.Source.Hash, nothing.Source.Hash), (host.Markers.State.LastGood, host.Markers.State.Pending));

        // The source before again: its first promotion does not shorten its new trial.
        host.Policy.Swap(throws);
        host.Policy.Decide(Manage(3));
        await host.Policy.Promoting.WaitAsync(TimeSpan.FromMinutes(1));
        host.Policy.Tick();
        Assert.Equal((binds.Source.Hash, throws.Source.Hash), (host.Markers.State.LastGood, host.Markers.State.Pending));
        Assert.Equal(binds.Source.Hash, host.Next().LastGoodSource()?.Hash);
    }

    /// <summary>
    /// A source swapped in once the promotion was made, before the session heard of it, goes back
    /// to the promoted one when it fails its trial, not to the one before.
    /// </summary>
    [Fact]
    public async Task ASourceSwappedInOnceThePromotionIsMadeGoesBackToThePromotedOne()
    {
        var (nothing, throws) = (images.Of("BindsNothing"), images.Of("ThrowsOnBindings"));
        using var host = new Promoting(images.Of("Binds"), nothing);
        var promoted = host.Policy.Active;
        await host.DiskGoesOnAsync();
        host.Policy.Swap(throws);
        Assert.Contains($"({nothing.Source.Hash[..12]}) is the last good one", host.Log.ToString());
        host.Throw(GenerationalPolicy.ThrowsToFallBack);
        Assert.Same(promoted, host.Policy.Active);
        Assert.Equal(nothing.Source.Hash, host.Markers.State.LastGood);
    }

    /// <summary>A source that does not start while a promotion waits for the disk only delays it.</summary>
    [Fact]
    public async Task ASourceThatDoesNotStartDelaysThePromotion()
    {
        var nothing = images.Of("BindsNothing");
        using var host = new Promoting(images.Of("Binds"), nothing);
        Assert.Empty(host.Policy.Swap(images.Of("ThrowsAsItStarts")));
        await host.DiskGoesOnAsync();
        Assert.Equal(nothing.Source.Hash, host.Markers.State.Pending);
        host.Policy.Tick();
        await host.Policy.Promoting.WaitAsync(TimeSpan.FromMinutes(1));
        host.Policy.Tick();
        Assert.Equal((nothing.Source.Hash, null), (host.Markers.State.LastGood, host.Markers.State.Pending));
        Assert.Equal(nothing.Source.Hash, host.Next().LastGoodSource()?.Hash);
    }

    /// <summary>
    /// The host ends while a promotion waits for the disk: a signal between two calls leaves the
    /// source to be tried again, a hang puts it aside, and the last good one stays either way.
    /// </summary>
    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public async Task APromotionChangesNothingOnceTheHostEnds(bool hangs)
    {
        var (binds, nothing) = (images.Of("Binds"), images.Of("BindsNothing"));
        using var host = new Promoting(binds, nothing);
        if (hangs) host.Markers.Hang(nothing.Source.Hash);
        else host.Markers.Terminated(callInFlight: false);
        await host.DiskGoesOnAsync();
        host.Policy.Tick();
        Assert.DoesNotContain("is the last good one", host.Log.ToString());
        var next = host.Next();
        Assert.Equal(binds.Source.Hash, next.LastGoodSource()?.Hash);
        Assert.Equal(hangs, next.State.Quarantined.Contains(nothing.Source.Hash));
    }

    /// <summary>
    /// kokeWM closes the session while a promotion waits for the disk: the source passed its trial,
    /// so it is the last good one if the disk has it before the process ends.
    /// </summary>
    [Fact]
    public async Task APromotionMadeAsTheSessionEndsWellCounts()
    {
        var nothing = images.Of("BindsNothing");
        using var host = new Promoting(images.Of("Binds"), nothing);
        host.Markers.EndWell();
        await host.DiskGoesOnAsync();
        var next = host.Next();
        Assert.Equal(nothing.Source.Hash, next.LastGoodSource()?.Hash);
        Assert.Empty(next.State.Quarantined);
    }

    /// <summary>A copy a host left as it removed it, part of it gone, is made again as its source is promoted.</summary>
    [Fact]
    public void ACopyThatIsNotWholeIsMadeAgain()
    {
        using var dir = new TempDir();
        var markers = PolicyMarkers.Open(dir.Sub("state"));
        var source = new SourceSet(dir.Path, [new SourceFile("A.cs", "// a"), new SourceFile("B.cs", "// b")]);
        var copy = MarkerFile.LastGoodCopy(dir.Sub("state"), source.Hash);
        Directory.CreateDirectory(copy);
        File.WriteAllText(Path.Combine(copy, "A.cs"), "// a");
        markers.Promote(source);
        Assert.Equal(source.Files, markers.LastGoodSource()?.Files);
    }

    /// <summary>
    /// A disk that refuses the promotion ends the session, as it does for any change of the
    /// markers, whether time passes next or a source is swapped in.
    /// </summary>
    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public async Task ADiskThatRefusesThePromotionIsSaid(bool swapped)
    {
        using var dir = new TempDir();
        bool full = false;
        var markers = PolicyMarkers.Open(dir.Sub("state"), (path, text) =>
        {
            if (Volatile.Read(ref full) && path.EndsWith(".cs", StringComparison.Ordinal)) throw new IOException("no space left");
            MarkerFile.WriteDurably(path, text);
        });
        var clock = new ManualClock();
        var policy = Serving(markers, clock);
        policy.Start(1, images.Of("Binds"));
        policy.Decide(Manage(1));
        Volatile.Write(ref full, true);
        clock.Advance(GenerationalPolicy.TrialTime);
        policy.Tick();
        await Assert.ThrowsAsync<IOException>(() => policy.Promoting);
        Assert.Throws<IOException>(() =>
        {
            if (swapped) policy.Swap(images.Of("BindsNothing"));
            else policy.Tick();
        });
        Assert.Null(markers.State.LastGood);
    }
}
