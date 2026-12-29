// SPDX-License-Identifier: GPL-3.0-or-later
using Koke.Policy.Sdk;
using Koke.Policy.Wire;
using W = Koke.Policy.Wire.V1;

namespace Koke.Policy.Host;

/// <summary>
/// The policy a session serves (m3-plan 3.29): kokeWM's requests and events go to the generation
/// that runs, in the SDK's types, and its answers and commands come back as the contract's.
/// <list type="bullet">
/// <item>A generation's binding callbacks carry its number (<see cref="CallbackIds"/>); a press
/// for another generation is answered with nothing.</item>
/// <item>Each call is contained: a policy that throws is logged (with its source lines) and
/// answered with no commands, which for a placement or an activation is an answer of the wrong
/// kind, so kokeWM applies FloatingPolicy's at once (ADR-018's Codex review addendum 2). A
/// generation that throws <see cref="ThrowsToFallBack"/> times in a row is given up: one on
/// trial for the generation that ran before it (else the built-in), the last good one for the
/// built-in.</item>
/// <item>Another generation is swapped in between two messages. Its bindings are always sent,
/// as a whole new declaration (none when it binds no key), so that none of the one before stays
/// (stage 1 of the contract). From stage 2, every generation opens with <c>ResetDeclarations</c>
/// and its declarations in one batch, its groups among them (none when it declares no group:
/// ADR-022 decision 15).</item>
/// <item>The policy's commands and answers go as the session's stage has them
/// (<see cref="TierGate"/>): from stage 2, the commands decided along with an answer go in it,
/// but for its UI commands (<c>UiDeclare</c>, <c>UiPatch</c>, <c>DeclareCursor</c>), which go
/// before it in a <c>Commands</c> of their own, as its images do (CP-M6-4's H4-C1, route (b)):
/// kokeWM applies them as they come, whatever it does with the answer (holds it past a lock or
/// a map, drops it late), so what the SDK holds of kokeWM's UI is what kokeWM holds.</item>
/// <item>kokeWM's evictions of images are heard for the connection's UI whatever generation
/// runs (one with no UI of its own, or one that throws on the event, among them): the next to
/// show an image sends it again (C5's verifier, J-4755).</item>
/// <item>A taskbar's request (stage 3) goes to the policy's <see cref="IPolicy.DecideToplevel"/>,
/// which allows it unless the policy says otherwise.</item>
/// <item>From stage 2 the world says no pointer: the policy's world has the pointer of the last
/// request or event that carried one.</item>
/// <item>A generation whose source is not the last good one is on trial (the markers say so,
/// before its entry runs) until it has run <see cref="TrialTime"/> and answered a request, and the
/// disk has its promotion, which the session does not wait for (issue #68).</item>
/// <item>When generations it let go stay held, or the host has grown past its memory limit (the
/// compiler's caches grow with every compilation, X4), it asks to be restarted. A source not
/// trusted yet that took the host past the limit as it was tried (the first generation or a
/// swapped one, whether it started or not) fails its trial (it is put aside).</item>
/// <item>Every generation's context carries kokeWM's default package (when the host was given one),
/// which a policy built with <see cref="PolicyBuilder"/> declares on a connection of stage 4 unless
/// it opts out.</item>
/// <item>Each call of a generation built from a source (its entry, its opening, its decisions
/// and its events, with the walk of the commands they return) is watched, when there is a
/// <see cref="Watchdog"/>: one that hangs is caught there. The SDK is told the time the call has
/// (<see cref="CallDeadline"/>), within which its GLSL helper fails cleanly (CX18-1). The built-in
/// policy is trusted, and not watched.</item>
/// <item>The report, when there is one, hears each generation that runs and each source that does
/// not become the policy that runs, or fails its trial (m3-plan 3.32).</item>
/// </list>
/// </summary>
sealed class GenerationalPolicy(
    Func<PolicyContext, IPolicy> builtin,
    GenerationLoader loader,
    PolicyMarkers? markers,
    TimeProvider clock,
    TextWriter log,
    string name,
    long memoryLimit = GenerationalPolicy.MemoryLimit,
    Watchdog? watchdog = null,
    Func<long>? workingSet = null,
    IPolicyReport? report = null,
    IDefaultPackage? defaultPackage = null)
{
    /// <summary>The calls in a row a generation may throw on before it is given up.</summary>
    public const int ThrowsToFallBack = 3;

    /// <summary>How long a generation on trial runs (and it answers a request) before its source is the last good one.</summary>
    public static readonly TimeSpan TrialTime = TimeSpan.FromSeconds(10);

    /// <summary>The generations let go that may stay held before the host asks to be restarted.</summary>
    public const int HeldToRestart = 4;

    /// <summary>The working set over which the host asks to be restarted, by default (m3-plan 3.29: some 300 MB).</summary>
    public const long MemoryLimit = 300L << 20;

    /// <summary>
    /// A generation on trial: the one to go back to, the source tried, since when, whether it
    /// answered a request, and, once it passed, its promotion on the way to the disk.
    /// </summary>
    sealed record Trial(Generation? Previous, SourceSet Source, long Since, bool Answered, Promotion? Promotion = null);

    readonly Func<long> _workingSet = workingSet ?? (() => Environment.WorkingSet);
    readonly IPolicyReport? _report = report;
    PolicyContext _context = new();
    TierGate _gate = new(1, log, name);
    // The number of the last generation built: the first is 0, whose callbacks are the policy's
    // own numbers, as M2's host sent them.
    int _numbers = -1;
    Generation? _active;
    Trial? _trial;
    int _throws;
    World _world = new();

    /// <summary>Whether the host should end with its restart code (the session asks for it between messages).</summary>
    public bool RestartWanted { get; private set; }

    /// <summary>The generation that runs (null before <see cref="Start"/>).</summary>
    public Generation? Active => _active;

    readonly TaskCompletionSource _proven = new(TaskCreationOptions.RunContinuationsAsynchronously);
    // The generation that runs, as it proves itself: since when it runs, and whether it answered.
    long _runningSince;
    bool _runningAnswered;

    /// <summary>
    /// Completes once the generation that runs has proven itself as a trial does: it ran
    /// <see cref="TrialTime"/> and answered a request, trusted or not (J-5966), and is on trial no
    /// more (a trial that passes is promoted first: CX6-2). The warm-up waits
    /// for it (<see cref="GenerationFeed"/>), so that the last good one's own death in its first
    /// seconds counts against it, as a death with no compile marked does. The built-in policy
    /// proves nothing: it serves while the last good one builds, which may take longer than the
    /// trial (a cache miss), and the last good one swapped in proves itself from its own start.
    /// </summary>
    public Task RunningProven => _proven.Task;

    /// <summary>
    /// kokeWM chose stage <paramref name="protocolVersion"/> of the contract, and takes
    /// <paramref name="nodeLimit"/> nodes in a slot of its UI (its Welcome's): the first generation
    /// is built, of <paramref name="first"/> when there is one and it loads, else the built-in, and
    /// its opening commands are returned (as its policy gives them: stage 1 keeps kokeWM's
    /// bindings when the policy declares none). The connection's UI (<see cref="PolicyContext.Ui"/>)
    /// is sized by the nodes, for every generation it serves.
    /// </summary>
    public IReadOnlyList<W.FromPolicy> Start(uint protocolVersion, PolicyImage? first, uint nodeLimit = UiSession.DefaultNodeLimit)
    {
        _context = new PolicyContext { ProtocolVersion = protocolVersion, Log = log, Ui = new UiSession(nodeLimit), DefaultPackage = defaultPackage };
        if (protocolVersion >= 3) log.WriteLine($"{name}: kokeWM takes {nodeLimit} nodes a slot");
        _gate = new TierGate(protocolVersion, log, name);
        if (first is not null && Activate(first, forceBindings: false) is { } frames) return frames;
        return Activate(Generation.OfBuiltin(++_numbers, builtin, _context), forceBindings: false);
    }

    /// <summary>The whole world kokeWM sent, on which the next requests and events are decided.</summary>
    public void See(W.World world) => _world = WireMapping.ToSdk(world, _world.Pointer);

    /// <summary>
    /// The answer to <paramref name="request"/> (after the commands decided along with it), and
    /// what a generation given up sends.
    /// </summary>
    public IReadOnlyList<W.FromPolicy> Decide(W.Request request)
    {
        var nothing = AnswerOf(request.Seq, new W.Reply { Commands = new W.Commands() });
        var active = _active ?? throw new InvalidOperationException("no generation runs before the session starts");
        if (WireMapping.PointerOf(request) is { } pointer) _world = _world with { Pointer = pointer };
        if (WireMapping.ToSdk(request) is not { } asked) return [nothing];
        if (asked is Request.Binding binding)
        {
            if (CallbackIds.Untag(active.Number, binding.Callback) is not { } own) return [nothing];
            asked = binding with { Callback = own };
        }
        List<W.FromPolicy> frames;
        try
        {
            List<W.FromPolicy> images = [];
            _context.Ui.BeginEmission();
            var (along, reply) = Watched(active.Hash, () =>
            {
                var decision = asked is Request.Toplevel toplevel
                    ? active.Policy.DecideToplevel(_world, toplevel)
                    : active.Policy.Decide(_world, asked);
                return (_gate.Commands(Outgoing(active, decision.Along, images)), _gate.Reply(ReplyOf(active, decision.Reply, images)));
            });
            var ui = TakeUi(along);
            if (reply.KindCase == W.Reply.KindOneofCase.Commands) ui.AddRange(TakeUi(reply.Commands.Commands_));
            frames = Emitted(_gate.Along
                ? [.. images, .. Sent(ui), AnswerOf(request.Seq, reply, along)]
                : [.. images, .. Sent([.. ui, .. along]), AnswerOf(request.Seq, reply)]);
            _throws = 0;
            _runningAnswered = true;
            if (_trial is { } trial) _trial = trial with { Answered = true };
        }
        catch (Exception e)
        {
            frames = [nothing, .. Threw(active, $"Decide({asked.GetType().Name})", e)];
        }
        Tick();
        return frames;
    }

    /// <summary>The commands for <paramref name="e"/>, and what a generation given up sends.</summary>
    public IReadOnlyList<W.FromPolicy> Notify(W.Event e)
    {
        var active = _active ?? throw new InvalidOperationException("no generation runs before the session starts");
        if (WireMapping.PointerOf(e) is { } pointer) _world = _world with { Pointer = pointer };
        if (!_gate.Hears(e) || WireMapping.ToSdk(e) is not { } told) return [];
        if (told is Event.ImagesEvicted evicted)
        {
            foreach (var key in evicted.Keys) _context.Ui.Forget(key);
        }
        // A shader kokeWM did not take for now (its key unknown, or past its budget) is sent again
        // with the next declarations; one whose form it refused is not (the same bytes, the same
        // refusal).
        if (told is Event.DeclarationsRefused refused)
        {
            foreach (var r in refused.Declarations)
            {
                if (r.Shader is { } key && (r.Reason == DeclarationRefusal.UnknownShader || (r.Kind == DeclarationKind.Shader && r.Reason == DeclarationRefusal.Budget)))
                    _context.Ui.ForgetShader(key);
            }
        }
        try
        {
            List<W.FromPolicy> images = [];
            _context.Ui.BeginEmission();
            var commands = Watched(active.Hash, () => _gate.Commands(Outgoing(active, active.Policy.Notify(_world, told), images)));
            var frames = Emitted([.. images, .. Sent(commands)]);
            _throws = 0;
            return frames;
        }
        catch (Exception ex)
        {
            return Threw(active, $"Notify({told.GetType().Name})", ex);
        }
    }

    /// <summary>
    /// Swaps in the generation of <paramref name="image"/> and returns its bindings and opening
    /// commands; nothing when it does not load (the generation that runs goes on).
    /// </summary>
    public IReadOnlyList<W.FromPolicy> Swap(PolicyImage image)
    {
        var frames = Activate(image, forceBindings: true) ?? [];
        // A collection is forced only when the generations not collected yet are over the limit.
        if (loader.Held(collect: false) > HeldToRestart && loader.Held(collect: true) is var held && held > HeldToRestart)
            WantRestart($"{held} generations it let go are still held (a thread or timer of theirs, say)");
        return frames;
    }

    /// <summary>The write of the promotion under way, if one is.</summary>
    internal Task Promoting => _trial?.Promotion?.Writing ?? Task.CompletedTask;

    /// <summary>
    /// Time passed: a generation on trial that has run long enough and answered is promoted, off
    /// this thread, and is the last good one at the first tick after that is on the disk (kokeWM
    /// pings every second). Only then does the generation that runs prove itself
    /// (<see cref="RunningProven"/>): the warm-up it lets start never compiles while a trial is
    /// pending (CX6-2). A generation runs from a little before its trial starts, so its own time
    /// alone could prove it first.
    /// </summary>
    public void Tick()
    {
        if (_trial is { Answered: true } trial && clock.GetElapsedTime(trial.Since) >= TrialTime)
        {
            if (markers is null) Passed(trial);
            else if (trial.Promotion is not { } promotion) _trial = trial with { Promotion = markers.BeginPromotion(trial.Source) };
            else if (promotion.Writing.IsCompleted)
            {
                // A disk that refused it ends the session, as any marker's does.
                promotion.Writing.GetAwaiter().GetResult();
                if (promotion.Stands == Promotion.Outcome.Made) Passed(trial);
            }
        }
        if (!_proven.Task.IsCompleted && _trial is null && _active is { Hash: not Generation.Builtin } && _runningAnswered && clock.GetElapsedTime(_runningSince) >= TrialTime)
            _proven.TrySetResult();
    }

    // `trial` passed, and its source is the last good one.
    void Passed(Trial trial)
    {
        Retire(trial.Previous);
        _trial = null;
        log.WriteLine($"{name}: generation {_active?.Number} ({Short(trial.Source.Hash)}) is the last good one");
        if (_active is { } active) _report?.Running(active.Number, active.Hash, onTrial: false);
    }

    // Before the trial is judged otherwise: a promotion that was made passed it, and one still
    // under way is called off (the next tick begins another if the trial goes on).
    void SettlePromotion()
    {
        if (_trial is not { Promotion: { } promotion } trial) return;
        if (promotion.Writing.IsFaulted) promotion.Writing.GetAwaiter().GetResult();
        if (markers!.Settle(promotion)) Passed(trial);
        else _trial = trial with { Promotion = null };
    }

    // Builds and activates the generation of `image`: on trial unless it is the last good one.
    // Null when it does not load or its opening throws. Either way, the host past its memory
    // limit asks to be restarted (Outgrew).
    IReadOnlyList<W.FromPolicy>? Activate(PolicyImage image, bool forceBindings)
    {
        SettlePromotion();
        string hash = image.Source.Hash;
        bool trusted = markers?.State.LastGood == hash;
        long before = _workingSet();
        if (!trusted) markers?.BeginTrial(hash);
        Generation generation;
        try
        {
            int number = ++_numbers;
            generation = Watched(hash, () => loader.Load(number, image, _context), starting: true);
        }
        catch (GenerationLoadException e)
        {
            log.WriteLine($"{name}: the policy {Short(hash)} does not load, the one that runs goes on: {e.Message}");
            NotStarted(hash, trusted, before, "does not load", [e.Message]);
            return null;
        }
        IReadOnlyList<W.FromPolicy> frames;
        try
        {
            frames = Opening(generation, forceBindings);
        }
        catch (Exception e)
        {
            log.WriteLine($"{name}: the policy {Short(hash)} threw as it started, the one that runs goes on: {e}");
            loader.Unload(generation);
            NotStarted(hash, trusted, before, "threw as it started", [e.ToString()]);
            return null;
        }
        var previous = _active;
        _active = generation;
        _throws = 0;
        Running();
        markers?.Activated(hash, trusted);
        if (trusted)
        {
            Retire(previous);
            if (_trial is { Previous: { } kept } && kept != previous) Retire(kept);
            _trial = null;
        }
        else
        {
            // The one to go back to stays the trusted one: a trial that replaces a trial lets the
            // tried one go.
            var keep = previous;
            if (_trial is { } earlier)
            {
                Retire(previous);
                keep = earlier.Previous;
            }
            _trial = new Trial(keep, image.Source, clock.GetTimestamp(), Answered: false);
        }
        log.WriteLine($"{name}: generation {generation.Number} ({Short(hash)}) runs{(trusted ? "" : ", on trial")}");
        _report?.Running(generation.Number, hash, onTrial: !trusted);
        if (Outgrew(hash, trusted, before))
        {
            markers?.FailTrial(hash);
            _report?.Failed(hash, "failed its trial (it took the host past its memory limit) and is put aside", []);
        }
        return frames;
    }

    // A generation starts to run: it proves itself from now on.
    void Running()
    {
        _runningSince = clock.GetTimestamp();
        _runningAnswered = false;
    }

    // The source of `hash` was tried and did not start (`problem`, with `details`): the trial of
    // the generation that runs, if one is, goes on, unless the source took the host past its limit.
    void NotStarted(string hash, bool trusted, long before, string problem, IReadOnlyList<string> details)
    {
        if (Outgrew(hash, trusted, before))
        {
            markers?.FailTrial(hash, stillOnTrial: _trial?.Source.Hash);
            _report?.Failed(hash, $"{problem}, and took the host past its memory limit: it is put aside", details);
            return;
        }
        if (!trusted) markers?.AbandonTrial(_trial?.Source.Hash);
        _report?.Failed(hash, problem, details);
    }

    // After the source of `hash` was tried, from a working set of `before`: the host past its
    // memory limit asks to be restarted. True when the source is not trusted and the host was
    // within the limit before: it took the host there, and the caller fails its trial (else every
    // next host would try it and end again, until kokeWM gave up on the host). A trusted source
    // is not blamed, nor one tried when the host was past the limit already (the compiler grew it).
    bool Outgrew(string hash, bool trusted, long before)
    {
        long after = _workingSet();
        if (after <= memoryLimit) return false;
        bool blamed = !trusted && before <= memoryLimit;
        if (blamed) log.WriteLine($"{name}: the policy {Short(hash)} took the host past its memory limit ({after >> 20} MiB): its source is put aside");
        WantRestart($"it has grown to {after >> 20} MiB");
        return blamed;
    }

    // A generation that is trusted already (the built-in, or the one a failed trial goes back
    // to), activated as it is: when its opening throws, only its bindings are dropped.
    IReadOnlyList<W.FromPolicy> Activate(Generation generation, bool forceBindings)
    {
        _active = generation;
        _throws = 0;
        Running();
        markers?.Activated(generation.Hash, trusted: true);
        _report?.Running(generation.Number, generation.Hash, onTrial: false);
        if (forceBindings) log.WriteLine($"{name}: generation {generation.Number} ({Short(generation.Hash)}) runs in its place");
        try
        {
            return Opening(generation, forceBindings);
        }
        catch (Exception e)
        {
            log.WriteLine($"{name}: generation {generation.Number} threw as it started: {e}");
            if (_gate.Resets) return Sent(Reset([]));
            return forceBindings ? Sent([new W.Command { SetBindings = new W.SetBindings() }]) : [];
        }
    }

    // What the policy sends as `generation` starts: its own opening commands; from stage 2 after a
    // Reset (Reset), else with a whole declaration of bindings when `forceBindings` (none, when it
    // binds no key).
    IReadOnlyList<W.FromPolicy> Opening(Generation generation, bool forceBindings)
    {
        List<W.FromPolicy> images = [];
        _context.Ui.BeginEmission();
        var commands = Watched(generation.Hash, () => _gate.Commands(Outgoing(generation, generation.Policy.Connected(_world), images)), starting: true);
        if (_gate.Resets) return Emitted([.. images, .. Sent(Reset(commands))]);
        if (forceBindings && !commands.Any(c => c.KindCase == W.Command.KindOneofCase.SetBindings))
            commands.Insert(0, new W.Command { SetBindings = new W.SetBindings() });
        return Emitted([.. images, .. Sent(commands)]);
    }

    // `frames` as the session sends them (Fitting): what the policy's SDK set of what kokeWM holds
    // to make them holds (UiSession's emission, begun before the call). Frames not sent (past the
    // contract's frame, or a call that threw) leave the emission to be undone by the next.
    List<W.FromPolicy> Emitted(List<W.FromPolicy> frames)
    {
        var sent = Fitting(frames);
        _context.Ui.Commit();
        return sent;
    }

    // `frames`, each within the contract's frame (ADR-022 decision 3: 1 MiB), which kokeWM would
    // not read and the writer would not write: the call that made a message past it threw.
    static List<W.FromPolicy> Fitting(List<W.FromPolicy> frames)
    {
        foreach (var frame in frames)
        {
            if (frame.CalculateSize() is var size && size > Frames.DefaultMaxFrame)
                throw new InvalidOperationException($"its {frame.MsgCase} came to a {size}-byte message, past the contract's {Frames.DefaultMaxFrame}-byte frame");
        }
        return frames;
    }

    // A generation's declarations as one batch of stage 2: ResetDeclarations, then its groups (an
    // empty declaration when it declares none, so that the groups of the one before go too), then
    // its commands.
    static List<W.Command> Reset(List<W.Command> commands)
    {
        List<W.Command> batch = [new W.Command { ResetDeclarations = new W.Empty() }];
        if (!commands.Any(c => c.KindCase == W.Command.KindOneofCase.DeclareGroups))
            batch.Add(new W.Command { DeclareGroups = new W.DeclareGroups() });
        return [.. batch, .. commands];
    }

    // A call of `generation` threw: logged, counted, and the generation given up at the limit.
    IReadOnlyList<W.FromPolicy> Threw(Generation generation, string call, Exception e)
    {
        log.WriteLine($"{name}: generation {generation.Number} ({Short(generation.Hash)}) threw in {call}; answered with nothing: {e}");
        if (++_throws < ThrowsToFallBack) return [];
        SettlePromotion();
        Generation back;
        if (_trial is { } trial)
        {
            log.WriteLine($"{name}: generation {generation.Number} threw {ThrowsToFallBack} times on trial: its source is put aside");
            markers?.FailTrial(generation.Hash);
            _report?.Failed(generation.Hash, $"failed its trial (it threw {ThrowsToFallBack} times in a row) and is put aside", [e.ToString()]);
            back = trial.Previous ?? Generation.OfBuiltin(++_numbers, builtin, _context);
            _trial = null;
        }
        else if (generation.Hash != Generation.Builtin)
        {
            log.WriteLine($"{name}: generation {generation.Number} threw {ThrowsToFallBack} times: the built-in policy takes over");
            _report?.Failed(generation.Hash, $"threw {ThrowsToFallBack} times in a row; the built-in policy runs", [e.ToString()]);
            back = Generation.OfBuiltin(++_numbers, builtin, _context);
        }
        else
        {
            _throws = 0;
            return [];
        }
        var frames = Activate(back, forceBindings: true);
        Retire(generation);
        return frames;
    }

    // Runs `call` of the generation of `hash` under the watchdog, unless it is the built-in: with
    // the start's limit when it starts the generation.
    T Watched<T>(string hash, Func<T> call, bool starting = false)
    {
        if (watchdog is null || hash == Generation.Builtin) return call();
        watchdog.Enter(hash, starting);
        // The SDK's own long work in the call (the GLSL helper) keeps within what the call has.
        using var deadline = CallDeadline.Within(watchdog.LimitOf(starting));
        try
        {
            return call();
        }
        finally
        {
            watchdog.Leave();
        }
    }

    void Retire(Generation? generation)
    {
        if (generation is not null && generation != _active) loader.Unload(generation);
    }

    void WantRestart(string why)
    {
        if (RestartWanted) return;
        RestartWanted = true;
        log.WriteLine($"{name}: asks to be restarted: {why}");
    }

    // `commands` as kokeWM gets them: bindings carry `generation`'s number, and an image (stage 3)
    // or a shader (stage 4) goes to `images` as a message of its own, to be sent before the
    // commands it came with.
    List<W.Command> Outgoing(Generation generation, IEnumerable<Command> commands, List<W.FromPolicy> images)
    {
        List<W.Command> wire = [];
        foreach (var command in commands)
        {
            if (command is Command.DeclareImage declared)
            {
                if (_gate.Image(WireMapping.ToWire(declared.Image)) is { } image) images.Add(new W.FromPolicy { DeclareImage = image });
            }
            else if (command is Command.DeclareShader shader)
            {
                if (_gate.Shader(WireMapping.ToWire(shader.Shader)) is { } sent) images.Add(new W.FromPolicy { DeclareShader = sent });
            }
            else
            {
                wire.Add(Tagged(generation, WireMapping.ToWire(command)));
            }
        }
        return wire;
    }

    W.Reply ReplyOf(Generation generation, Reply reply, List<W.FromPolicy> images)
    {
        if (reply is Reply.Run run && run.Commands.Any(c => c is Command.DeclareImage or Command.DeclareShader))
        {
            Outgoing(generation, run.Commands.Where(c => c is Command.DeclareImage or Command.DeclareShader), images);
            reply = new Reply.Run([.. run.Commands.Where(c => c is not (Command.DeclareImage or Command.DeclareShader))]);
        }
        var wire = WireMapping.ToWire(reply);
        if (wire.KindCase == W.Reply.KindOneofCase.Commands)
        {
            foreach (var command in wire.Commands.Commands_) Tagged(generation, command);
        }
        return wire;
    }

    static W.Command Tagged(Generation generation, W.Command command)
    {
        if (command.KindCase != W.Command.KindOneofCase.SetBindings) return command;
        foreach (var binding in command.SetBindings.Bindings)
        {
            if (binding.Action?.Callback is { } callback) callback.Value = CallbackIds.Tag(generation.Number, callback.Value);
        }
        return command;
    }

    static W.FromPolicy AnswerOf(ulong seq, W.Reply reply, IReadOnlyList<W.Command>? along = null) => new()
    {
        Answer = new W.Answer { Seq = seq, Reply = reply, Along = along is { Count: > 0 } ? new W.Commands { Commands_ = { along } } : null },
    };

    // The UI commands of `commands`, taken out of them in their order: they go before the
    // answer they were decided with, in a Commands of their own (CP-M6-4's H4-C1, route (b)).
    static List<W.Command> TakeUi(IList<W.Command> commands)
    {
        List<W.Command> ui = [.. commands.Where(IsUi)];
        for (int at = commands.Count - 1; at >= 0; at--)
        {
            if (IsUi(commands[at])) commands.RemoveAt(at);
        }
        return ui;
    }

    static bool IsUi(W.Command command) => command.KindCase is W.Command.KindOneofCase.UiDeclare
        or W.Command.KindOneofCase.UiPatch or W.Command.KindOneofCase.DeclareCursor or W.Command.KindOneofCase.ShowOverlay;

    // `commands` as the policy sends them on its own: none, or one message.
    static List<W.FromPolicy> Sent(IReadOnlyList<W.Command> commands) =>
        commands.Count == 0 ? [] : [new W.FromPolicy { Commands = new W.Commands { Commands_ = { commands } } }];

    static string Short(string hash) => hash.Length > 12 ? hash[..12] : hash;
}
