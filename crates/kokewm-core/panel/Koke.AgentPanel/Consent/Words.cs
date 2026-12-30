// SPDX-License-Identifier: GPL-3.0-or-later
namespace Koke.AgentPanel.Consent;

/// <summary>
/// What the controls say. Control never implies viewing nor the other way around: a text
/// about one says so about the other.
/// </summary>
internal static class Words
{
    public static readonly Say AskWindowControl = Say("ウィンドウの操作を許可しますか？", "Allow window control?");
    public static readonly Say AskDesktopControl = Say("デスクトップの操作を許可しますか？", "Allow desktop control?");
    public static readonly Say AskWindowView = Say("ウィンドウの閲覧を許可しますか？", "Allow window viewing?");
    public static readonly Say AskDesktopView = Say("デスクトップの閲覧を許可しますか？", "Allow desktop viewing?");

    public static readonly Say WholeDesktop = Say("デスクトップ全体", "Entire desktop");
    public static readonly Say AllDisplays = Say("すべてのディスプレイ", "All displays");

    public static readonly Say InputToWindow = Say("このウィンドウでクリック、スクロール、キー入力ができます", "It can click, scroll and type in this window.");
    public static readonly Say InputToApps = Say("すべてのアプリでクリック、スクロール、キー入力ができます", "It can click, scroll and type in every app.");
    public static readonly Say WindowIsTaken = Say("許可中は、あなたはこのウィンドウを操作できません", "You cannot use this window meanwhile.");
    public static readonly Say AppsAreTaken = Say("許可中は、あなたはアプリを操作できません", "You cannot use your apps meanwhile.");
    public static readonly Say OwnSeat = Say("エージェント専用のポインターとキーボードを使います", "It uses a pointer and keyboard of its own.");
    public static readonly Say OrYourSeat = Say("アプリが対応していない場合は、あなた自身の入力と同じように届きます", "If an app cannot use them, its input looks like your own.");
    public static readonly Say YourSeat = Say("アプリには、あなた自身の入力と同じように届きます", "To apps, its input looks like your own.");
    public static readonly Say ImagesOfWindow = Say("このウィンドウの表示内容を画像で取得できます", "It can take images of this window.");
    public static readonly Say ImagesOfDisplays = Say("すべてのディスプレイの表示内容を画像で取得できます", "It can take images of all displays.");
    public static readonly Say NothingIsTaken = Say("あなたの操作はそのまま続けられます", "You can keep working as usual.");

    public static readonly Say AlreadyViews = Say("閲覧は許可済みです。許可すると閲覧と操作の両方ができます", "It can already view this, and could then do both.");
    public static readonly Say AlreadyViewsSome = Say("一部のウィンドウの閲覧は許可済みです", "It can already view some of the windows.");
    public static readonly Say WithoutViewing = Say("画面の閲覧は含みません", "Viewing the screen is not included.");
    public static readonly Say AlreadyControls = Say("操作は許可済みです。許可すると閲覧と操作の両方ができます", "It can already control this, and could then do both.");
    public static readonly Say AlreadyControlsSome = Say("一部のウィンドウの操作は許可済みです", "It can already control some of the windows.");
    public static readonly Say WithoutControl = Say("操作は含みません", "Control is not included.");

    public static readonly Say Conflict = Say("許可すると「終了予定」の許可は終了します", "Allowing this ends the grants marked \"Ends\".");
    public static readonly Say AskWindowBoth = Say("ウィンドウの閲覧と操作を許可しますか？", "Allow viewing and control of this window?");
    public static readonly Say AskDesktopBoth = Say("デスクトップの閲覧と操作を許可しますか？", "Allow viewing and control of the desktop?");
    public static readonly Say AllowBoth = Say("閲覧と操作を許可", "Allow viewing and control");
    public static readonly Say UntilReturned = Say("エージェントが返却するまで有効", "Until the agent returns access");
    public static readonly Say Renewable = Say("最長 {Limit} 分（延長できます）", "Up to {Limit} min (can be extended)");
    public static readonly Say Idle = Say("{Unused} 分使われないと終了", "Ends after {Unused} min without use");
    public static readonly Say IdleOrAway = Say("{Unused} 分使われないか、{Away} 分離席すると終了", "Ends after {Unused} min without use or {Away} min away");

    public static readonly Say Both = Say("閲覧・操作中", "View + control");
    public static readonly Say EndsControl = Say("操作のみ終了予定", "Control ends");
    public static readonly Say EndsViewing = Say("閲覧のみ終了予定", "Viewing ends");
    public static readonly Say Open = Say("一覧", "List");
    public static readonly Say Close = Say("閉じる", "Close");
    public static readonly Say Extend = Say("延長", "Extend");
    public static readonly Say Unused = Say("使われていません", "Not in use");
    public static readonly Say Away = Say("入力がありません", "No user input");
    public static readonly Say Limit = Say("まもなく上限", "Near time limit");
    public static readonly Say EndedUnused = Say("{Minutes} 分間使われなかったため終了しました", "Ended after {Minutes} min without use.");
    public static readonly Say EndedAway = Say("{Minutes} 分間入力がなかったため終了しました", "Ended after {Minutes} min without input.");
    public static readonly Say EndedLimit = Say("上限の {Minutes} 分に達しました", "Access reached the {Minutes} min limit.");
    public static readonly Say BeforeSeconds = Say("残り", "");
    public static readonly Say AfterSeconds = Say("秒", "s left");

    public static readonly Say Deny = Say("拒否", "Deny");
    public static readonly Say SwitchAndAllow = Say("切り替えて許可", "Switch and allow");
    public static readonly Say AllowControl = Say("操作を許可", "Allow control");
    public static readonly Say AllowViewing = Say("閲覧を許可", "Allow viewing");

    public static readonly Say Controlled = Say("操作中", "Control");
    public static readonly Say Viewed = Say("閲覧中", "View");
    public static readonly Say Ends = Say("終了予定", "Ends");
    public static readonly Say TakeBack = Say("取り戻す", "Take back");
    public static readonly Say StopViewing = Say("閲覧を終了", "Stop viewing");
    public static readonly Say StopAll = Say("すべて終了", "Stop all");

    public static readonly Say SomeJoint = Say("閲覧・操作 {Joint} 件", "View + control {Joint}");
    public static readonly Say SomeControlled = Say("操作 {Controls} 件", "Control {Controls}");
    public static readonly Say SomeViewed = Say("閲覧 {Views} 件", "View {Views}");
    public static readonly Say CompactDesktop = Say("デスクトップ全体", "Desktop");
    public static readonly Say InControl = Say("操作中 · Agent #{Peer}", "Agent #{Peer} in control");

    public static readonly Say Number = Say("#{Peer}", "#{Peer}");
    public static readonly Say Pid = Say("PID {Pid}", "PID {Pid}");
    /// <summary>Of an agent without a name. Not one text, so that the built-in font has its hyphen.</summary>
    public static readonly Say NumberAndPid = new Say.Join(Say("Agent #{Peer}", "Agent #{Peer}"), Pid);
    /// <summary>Beside the name.</summary>
    public static readonly Say InControlNow = Say("操作中", "in control");

    /// <summary>The notices are the protocol's English reasons.</summary>
    public static readonly Say Notice = new Say.Known(Data.Notice,
    [
        new("Control returned", "許可を取り消しました"),
        new("Agent returned control", "エージェントが許可を返却しました"),
        new("Access expired", "許可の期限が切れました"),
        new("Agent disconnected", "エージェントが切断しました"),
        new("Window closed", "ウィンドウが閉じられました"),
        new("Display unavailable", "ディスプレイを使用できません"),
        new("Target unavailable", "対象を使用できません"),
        new("Agent seat unavailable", "エージェントの入力を準備できません"),
        new("Agent control turned off", "エージェントの操作を無効にしました"),
    ]);

    private static Say Say(string ja, string en) => new Say.Words(ja, en);
}
