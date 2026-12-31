using System.Runtime.InteropServices;
using Kasane.Panel.Services;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Hosting;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Animation;
using Windows.Graphics;

namespace Kasane.Panel.Pages;

public sealed partial class DisplayPage
{
    Stand _left = null!, _tall = null!;

    double FullHeight => SampleBox.Height + NoteBox.Height;

    void MakeFloat()
    {
        _left = new Stand(this, "見本", AppWindow, TitleRow, WindowMarks, Slot, Contents)
        {
            Full = () => FullHeight, Kept = () => Prefs.SampleFolded, Keep = folded => Prefs.SampleFolded = folded,
        };
        _tall = new Stand(this, "縦長の見本", TallWindow, TallTitle, TallMarks, TallSlot, TallBox)
        {
            Follows = true, Full = () => TallBox.Height, Kept = () => Prefs.TallFolded, Keep = folded => Prefs.TallFolded = folded,
        };
        _tall.Along = Prefs.SampleFolded;
        _left.Opened += _tall.Follow;
        foreach (var stand in new[] { _left, _tall }) stand.Start();
        foreach (var band in new[] { TitleGround, NoteGround, TallGround, _left.FloatGround, _tall.FloatGround })
        {
            CutToSize(band);
            band.SizeChanged += (_, _) => ShowBands();
        }
        MakeBands();
    }

    /// <summary>
    /// はみ出した中身を見せないように、部品の大きさで切る。合成の側の切り抜きなので、大きさには自分で付いてくる。
    /// UIElement.Clip を使い、しまう・出すの 1 コマごとに枠を変えると、続けて押したあとに
    /// Microsoft.UI.Xaml.dll の中で落ちた（枠を作り直しても、使い回しても。2026-12-26）。
    /// </summary>
    static void CutToSize(UIElement one) => ElementCompositionPreview.GetElementVisual(one).Clip = Controls.Tilt.Compositor.CreateInsetClip();

    /// <summary>印の形と名前を、今の様子に合わせる（片方が動くと、もう片方の名前も変わる）。</summary>
    void ShowMarks()
    {
        _left.ShowMarks();
        _tall.ShowMarks();
    }

    /// <summary>パネルを閉じるときに、切り離した窓も閉じる（残すとパネルが終わらない）。</summary>
    public void CloseFloat()
    {
        _left.Close();
        _tall.Close();
    }

    /// <summary>確かめる用: 題の帯をつかんで (dx, dy) だけ引いて放したときと同じ道を通る（本物のカーソルは動かさない）。</summary>
    public void PreviewDrag(int dx, int dy, bool tall = false) => (tall ? _tall : _left).PreviewDrag(dx, dy);

    // ---- 帯の下の絵 ----

    BandGround.Picture? _leftGround, _tallGround;
    double _strength = 1;

    async void MakeBands()
    {
        void Read()
        {
            var strength = Prefs.SampleBand / 100.0;
            if (_strength == strength) return;
            _strength = strength;
            ShowBands();
        }
        Read();
        Prefs.Changed += Read;
        try
        {
            // 字を消した絵から作る（帯の下に字は掛からないが、ぼかしで字の色がにじまないように）
            if ((_samples.PathOf("rect-erased") ?? _samples.PathOf("before")) is { } path) _leftGround = await BandGround.MakeAsync(path, 0.75);
            _tallGround = await BandGround.MakeAsync(TallPath("-erased"), 0);
            ShowBands();
        }
        catch (Exception)
        {
            // 帯の下の絵は飾り。作れなければ、透けない帯のまま
        }
    }

    /// <summary>帯の下の絵を、見本の絵の続きに見える所へ置く。</summary>
    void ShowBands()
    {
        var (wide, tall) = (Sample.Width, Sample.Height);
        var cut = (tall - SampleBox.Height) / 2; // 上下で切って隠している分
        foreach (var band in new[] { TitleGround, _left.FloatGround, NoteGround })
            BandGround.Put(band, _leftGround, _strength, wide, tall, (band.ActualWidth - wide) / 2, band == NoteGround ? cut - tall : SampleFloat.Bar - cut);
        foreach (var band in new[] { TallGround, _tall.FloatGround })
            BandGround.Put(band, _tallGround, _strength, TallPicture.Width, TallPicture.Height, Canvas.GetLeft(TallPicture), 0);
    }

    // ---- 1 枚の見本 ----

    /// <summary>
    /// 見本 1 枚の置き場所と、切り離した窓。
    /// − はその場でしまう（題の帯だけ残し、下の縁が上がる）。□ は別の窓へ切り離し、もう一度で戻す。× は元の所へ戻してからしまう。
    /// 題の帯の空いた所をつかんで引いても切り離せ、元の所の近くで放すと吸い付いて戻る。頁の側には、いつも題の帯が残る。
    /// 中身（<paramref name="contents"/>）は作り直さず、頁と別の窓の間で移すだけ。
    /// </summary>
    sealed class Stand(DisplayPage page, string name, Grid window, Grid title, StackPanel marks, Grid slot, FrameworkElement contents)
    {
        /// <summary>しまう・動く長さ（ms）、つかんでから切り離すまでの距離と、吸い付く近さ（どちらも DIP）。</summary>
        const double MoveMs = 220, Tear = 6, Near = 44;

        static readonly Windows.UI.ViewManagement.UISettings Motion = new();

        /// <summary>中身の高さ。</summary>
        public required Func<double> Full { get; init; }
        /// <summary>しまってあるか（次に開いたときも同じ）と、その残し方。</summary>
        public required Func<bool> Kept { get; init; }
        public required Action<bool> Keep { get; init; }

        /// <summary>隣の − に付いて動くので、頁の側の帯に − を置かないか。</summary>
        public bool Follows { get; init; }

        /// <summary>頁の側の場所が、開いた・閉じた。</summary>
        public event Action<bool>? Opened;

        readonly List<(Button? Fold, Button Float, Button Shut)> _marks = [];
        SampleFloat? _float;
        Button? _pressed;
        bool _floatFolded, _slotOpen = true;
        RectInt32? _lastPlace;
        Storyboard? _slotMove;

        public bool Floating { get; private set; }
        /// <summary>隣の見本と一緒にしまわれているか（自分でしまったのとは別に覚え、隣が戻れば戻る）。</summary>
        public bool Along { get; set; }
        /// <summary>切り離した窓の題の帯の下に、絵を敷く所。</summary>
        public Canvas FloatGround { get; } = new() { IsHitTestVisible = false };

        bool Folded => Floating ? _floatFolded : Kept() || Along;

        /// <summary>しまう・出すと、2 枚とも動くか（どちらも元の所にあり、縦長を × で閉じていない）。</summary>
        bool Both => !page._left.Floating && !page._tall.Floating && page._tall.HasHome && !page._tall.Kept() && page._left.Folded == page._tall.Folded;

        public void Start()
        {
            AddMarks(marks, docked: true);
            Attach(title);
            AttachPicture();
            CutToSize(slot);
            _slotOpen = !Folded;
            FitSlot();
            ShowMarks();
            // ほかの頁を見ている間は、切り離した窓も隠す
            page.RegisterPropertyChangedCallback(VisibilityProperty, (_, _) =>
            {
                if (!Floating) return;
                if (page.Visibility == Visibility.Visible) _float!.AppWindow.Show(false);
                else _float!.AppWindow.Hide();
            });
        }

        public void Close()
        {
            _float?.Close();
            _float = null;
        }

        /// <summary>隣の見本が開いた・閉じたのに合わせる。</summary>
        public void Follow(bool open)
        {
            Along = !open;
            if (!Floating) OpenSlot(!Folded);
            ShowMarks();
        }

        // ---- 3 つの印 ----

        void AddMarks(StackPanel row, bool docked)
        {
            Button Mark(string glyph, Action act)
            {
                var button = new Button
                {
                    Width = 32, Height = 28, Padding = new Thickness(0), Background = new SolidColorBrush(Microsoft.UI.Colors.Transparent), BorderThickness = new Thickness(0),
                    VerticalAlignment = VerticalAlignment.Center, Content = new FontIcon { Glyph = glyph, FontSize = 9, Foreground = Look.Brush("Text2Brush") },
                };
                button.Click += (_, _) =>
                {
                    _pressed = button;
                    act();
                };
                row.Children.Add(button);
                return button;
            }
            var fold = Follows && docked ? null : Mark("\uE921", ToggleFold);
            var apart = Mark("\uE922", ToggleFloat);
            _marks.Add((fold, apart, Mark("\uE8BB", () =>
            {
                if (fold is null && Folded && !Floating) ToggleFold();
                else PutAway();
            })));
        }

        public void ShowMarks()
        {
            for (var i = 0; i < _marks.Count; i++)
            {
                var (fold, apart, shut) = _marks[i];
                var docked = i == 0;
                var away = docked && Folded && !Floating;
                var turn = (Both ? "見本を両方" : $"{name}を") + (Folded ? "出す" : "しまう");
                if (fold is not null) Set(fold, Folded ? "\uE70D" : "\uE921", turn);
                Set(apart, Floating ? "\uE923" : "\uE922", Floating ? $"{name}を元の所へ戻す" : $"{name}を別の窓に切り離す");
                if (fold is null && away) Set(shut, "\uE70D", turn);
                else Set(shut, "\uE8BB", Floating ? "元の所へ戻して、しまう" : $"{name}をしまう");
                // しまってあるときの左の × は働く先が無いので、場所だけ残して見せない
                if (fold is not null) Rest(shut, away, fold);
                // 狭い頁では、左の見本のタブの幅を優先する
                var tight = docked && window == page.AppWindow && window.Width < 430;
                apart.Visibility = shut.Visibility = tight ? Visibility.Collapsed : Visibility.Visible;
            }
            static void Rest(Button button, bool rest, Button next)
            {
                if (button.IsHitTestVisible == !rest) return;
                // キーで押したときは、焦点を ⌄ へ渡す
                if (rest && button.FocusState != FocusState.Unfocused) next.Focus(button.FocusState);
                button.Opacity = rest ? 0 : 1;
                button.IsHitTestVisible = button.IsTabStop = !rest;
                AutomationProperties.SetAccessibilityView(button, rest ? Microsoft.UI.Xaml.Automation.Peers.AccessibilityView.Raw : Microsoft.UI.Xaml.Automation.Peers.AccessibilityView.Content);
            }
            static void Set(Button button, string glyph, string name)
            {
                var icon = (FontIcon)button.Content;
                if (icon.Glyph != glyph) icon.Glyph = glyph;
                AutomationProperties.SetName(button, name);
                Tip.Set(button, name);
            }
        }

        void ToggleFold()
        {
            if (Floating)
            {
                _floatFolded = !_floatFolded;
                var now = _float!.Place;
                Glide(now, now with { Height = Pixels(SampleFloat.Bar + (_floatFolded ? 0 : Full())) }, null);
            }
            else if (Follows && Both) page._left.Put(!Folded); // 左に付いて、自分も動く
            else Put(!Folded);
            page.ShowMarks();
        }

        /// <summary>元の所で、この見本をしまう・出す。</summary>
        void Put(bool fold)
        {
            Settled(fold);
            OpenSlot(!fold);
        }

        /// <summary>自分の印でしまった・出した。隣に合わせていた分は、もう数えない。</summary>
        void Settled(bool folded)
        {
            Along = false;
            if (Kept() != folded) Keep(folded);
        }

        void ToggleFloat()
        {
            if (Floating)
            {
                ComeHome(fold: false);
                return;
            }
            var from = Dock();
            // 場所は、押した今のマウスで決める（切り離すと頁の並びが動くので、その前に）
            var to = Prefs.SamplePlace == "mouse" ? AtHand(from) : _lastPlace is { } last ? @from with { X = last.X, Y = last.Y } : Beside(from);
            TearOff(from);
            Glide(from, to, () => _lastPlace = to);
        }

        void PutAway()
        {
            if (Floating) ComeHome(fold: true);
            else if (!Folded)
            {
                Put(fold: true);
                page.ShowMarks();
            }
        }

        // ---- 頁の側の置き場所 ----

        /// <summary>大きさが変わったとき、置き場所の高さを合わせる（動かさずに）。</summary>
        public void FitSlot()
        {
            if (_slotMove is not null) return; // 動いている間は、着いたときに合わせる
            slot.Height = _slotOpen ? Full() : 0;
        }

        void OpenSlot(bool open)
        {
            if (_slotOpen == open) return;
            _slotOpen = open;
            Opened?.Invoke(open);
            _slotMove?.Pause();
            var from = slot.ActualHeight;
            if (!Motion.AnimationsEnabled)
            {
                _slotMove = null;
                FitSlot();
                return;
            }
            var move = new DoubleAnimation
            {
                From = from, To = open ? Full() : 0, Duration = TimeSpan.FromMilliseconds(MoveMs), EnableDependentAnimation = true,
                EasingFunction = new CubicEase { EasingMode = EasingMode.EaseOut },
            };
            Storyboard.SetTarget(move, slot);
            Storyboard.SetTargetProperty(move, "Height");
            var board = _slotMove = new Storyboard { Children = { move } };
            board.Completed += (_, _) =>
            {
                if (_slotMove != board) return; // もう次の動きが始まっている
                StopSlot();
                FitSlot();
            };
            board.Begin();
        }

        void StopSlot()
        {
            _slotMove?.Stop();
            _slotMove = null;
        }

        // ---- 切り離す・戻す ----

        double Scale1 => page.XamlRoot?.RasterizationScale ?? 1;
        int Pixels(double dip) => (int)Math.Round(dip * Scale1);

        IntPtr Panel() => Microsoft.UI.Win32Interop.GetWindowFromWindowId(page.XamlRoot.ContentIslandEnvironment.AppWindowId);

        /// <summary>元の所が頁に出ているか（縦長の見本は、頁が狭いと場所ごと消える）。</summary>
        bool HasHome => window.Visibility == Visibility.Visible;

        /// <summary>元の所（画面の画素。中身を出したときの大きさ）。</summary>
        RectInt32 Dock()
        {
            var at = window.TransformToVisual(null).TransformPoint(new(0, 0));
            var origin = new PointInt32(0, 0);
            ClientToScreen(Panel(), ref origin);
            return new(origin.X + Pixels(at.X), origin.Y + Pixels(at.Y), Pixels(window.ActualWidth), Pixels(SampleFloat.Bar + page.FullHeight));
        }

        /// <summary>押した □ のすぐそば（<see cref="Services.AtHand"/>）。3 つの印は隠さず、設定・見出しの切り替え・ほかの窓も、なるべく避ける。</summary>
        RectInt32 AtHand(RectInt32 from)
        {
            RectInt32 Of(FrameworkElement one) => Services.AtHand.Of(one, Panel());
            var pressed = Of((FrameworkElement?)_pressed ?? marks);
            GetWindowRect(Panel(), out var panel);
            // 左の見本を切り離すと、設定が題の帯のすぐ下まで上がってくる
            var (column, below) = (Of(page.Body), this == page._left ? from.Y + Pixels(SampleFloat.Bar) : Of(page.PageScroller).Y);
            var head = Of(page.NameRow);
            List<(RectInt32, int)> spare =
            [
                (new(column.X, below, column.Width, panel.Bottom - below), 1),
                (new(panel.Left, panel.Top, panel.Right - panel.Left, head.Y + head.Height - panel.Top), 3),
                (Of(title), 3), // 左の見本の帯には、設定のタブがある
            ];
            if (SamplePreview.Area is { } english) spare.Add((english, 1));
            foreach (var other in new[] { page._left, page._tall })
                if (other != this && other.Floating) spare.Add((other._float!.Place, 1));
            return Services.AtHand.Beside(Services.AtHand.Point(pressed), Of(marks), new(from.Width, from.Height), Pixels(SampleFloat.Bar), Pixels(8), [.. spare]);
        }

        /// <summary>パネルの隣の空いた所。もう 1 枚の見本と、英文の窓がある所は避ける。</summary>
        RectInt32 Beside(RectInt32 from)
        {
            GetWindowRect(Panel(), out var panel);
            var work = Microsoft.UI.Windowing.DisplayArea.GetFromWindowId(page.XamlRoot.ContentIslandEnvironment.AppWindowId, Microsoft.UI.Windowing.DisplayAreaFallback.Nearest).WorkArea;
            var gap = 12;
            var taken = new List<RectInt32>();
            if (SamplePreview.Area is { } english) taken.Add(english);
            foreach (var other in new[] { page._left, page._tall })
                if (other != this && other.Floating) taken.Add(other._float!.Place);
            var spots = new List<RectInt32> { @from with { X = panel.Right + gap }, @from with { X = panel.Left - gap - from.Width } };
            foreach (var one in taken)
            {
                spots.Add(@from with { X = one.X + one.Width + gap });
                spots.Add(@from with { X = one.X - gap - from.Width });
                spots.Add(@from with { X = one.X, Y = one.Y + one.Height + gap });
            }
            bool Fits(RectInt32 r) => r.X >= work.X && r.X + r.Width <= work.X + work.Width && r.Y >= work.Y && r.Y + r.Height <= work.Y + work.Height
                && (r.X >= panel.Right || r.X + r.Width <= panel.Left);
            foreach (var spot in spots)
                if (Fits(spot) && !taken.Any(t => Overlap(t, spot))) return spot;
            return @from with { X = Math.Min(from.X + Pixels(48), work.X + work.Width - from.Width), Y = Math.Max(work.Y, from.Y - Pixels(48)) };

            static bool Overlap(RectInt32 a, RectInt32 b) => a.X < b.X + b.Width && b.X < a.X + a.Width && a.Y < b.Y + b.Height && b.Y < a.Y + a.Height;
        }

        /// <summary>中身を別の窓へ移す（見た目の位置は同じ）。</summary>
        void TearOff(RectInt32 at)
        {
            if (_float is null)
            {
                _float = new SampleFloat(Panel(), name, FloatGround);
                AddMarks(_float.Marks, docked: false);
                Attach(_float.TitleRow);
            }
            Floating = true;
            _floatFolded = false;
            _float.Root.RequestedTheme = page.ActualTheme;
            _float.Unit = Scale1;
            slot.Children.Remove(contents);
            _float.Body.Children.Add(contents);
            _float.Place = at;
            _float.AppWindow.Show(false);
            OpenSlot(false);
            page.ShowMarks();
        }

        void ComeHome(bool fold)
        {
            _lastPlace = _float!.Place;
            if (!HasHome)
            {
                Settle(fold);
                return;
            }
            if (!fold) OpenSlot(true);
            _float.Unit = Scale1;
            var home = Dock();
            Glide(_float.Place, fold ? home with { Height = Pixels(SampleFloat.Bar) } : home, () => Settle(fold));
        }

        void Settle(bool fold)
        {
            if (!Floating) return;
            Floating = _floatFolded = false;
            _float!.Body.Children.Remove(contents);
            slot.Children.Add(contents);
            Settled(fold);
            StopSlot();
            if (_slotOpen == fold)
            {
                _slotOpen = !fold;
                Opened?.Invoke(_slotOpen);
            }
            page.Arrange(page.ActualWidth, page.ActualHeight);
            page.ShowMarks();
            // 頁の側が描かれてから隠す（先に隠すと、一瞬だけ空く）
            page.DispatcherQueue.TryEnqueue(Microsoft.UI.Dispatching.DispatcherQueuePriority.Low, () =>
            {
                if (!Floating) _float?.AppWindow.Hide();
            });
        }

        // ---- つかんで動かす ----

        bool _dragging, _torn, _stuck;
        PointInt32 _grabbed;
        RectInt32 _start;

        void Attach(Grid bar)
        {
            bar.PointerPressed += (_, e) =>
            {
                // タブや印の上ではなく、空いた所をつかんだときだけ
                if (!ReferenceEquals(e.OriginalSource, bar) || !e.GetCurrentPoint(bar).Properties.IsLeftButtonPressed || !bar.CapturePointer(e.Pointer)) return;
                StopGlide();
                GetCursorPos(out _grabbed);
                (_dragging, _torn, _stuck) = (true, Floating, false);
                _start = Floating ? _float!.Place : Dock();
            };
            bar.PointerMoved += (_, _) => { if (_dragging) Drag(); };
            bar.PointerReleased += (_, e) => { bar.ReleasePointerCapture(e.Pointer); LetGo(); };
            bar.PointerCaptureLost += (_, _) => LetGo();
            bar.DoubleTapped += (_, e) => { if (ReferenceEquals(e.OriginalSource, bar) && (!Follows || Floating || Folded)) ToggleFold(); };
        }

        bool _pictureHeld;

        /// <summary>
        /// 切り離している間は、中身（絵と一言）をつかんでも動かせる。押しただけでは何も起きず、少し動いてから窓を動かし始める
        /// （ポイント・右クリックの見せ方はそのまま。中のボタンは、押したことをここへ伝えない）。頁の側では動かさない。
        /// </summary>
        void AttachPicture()
        {
            void Follow(Microsoft.UI.Xaml.Input.PointerRoutedEventArgs e)
            {
                if (_pictureHeld && !_dragging)
                {
                    GetCursorPos(out var now);
                    if (!Floating || !e.GetCurrentPoint(contents).Properties.IsLeftButtonPressed) _pictureHeld = false;
                    else if (Math.Abs(now.X - _grabbed.X) + Math.Abs(now.Y - _grabbed.Y) >= Pixels(Tear) && contents.CapturePointer(e.Pointer))
                    {
                        StopGlide();
                        (_dragging, _torn, _stuck) = (true, true, false);
                    }
                }
                if (_pictureHeld && _dragging) Drag();
            }
            void Release()
            {
                if (!_pictureHeld) return;
                _pictureHeld = false;
                LetGo();
            }
            contents.PointerPressed += (_, e) =>
            {
                if (!Floating || _dragging || _glide is not null || !e.GetCurrentPoint(contents).Properties.IsLeftButtonPressed) return;
                GetCursorPos(out _grabbed);
                (_pictureHeld, _start) = (true, _float!.Place);
            };
            contents.PointerMoved += (_, e) => Follow(e);
            contents.PointerExited += (_, e) => Follow(e); // 速く引いて、窓の外へ先に出たとき
            contents.PointerReleased += (_, e) =>
            {
                contents.ReleasePointerCapture(e.Pointer);
                Release();
            };
            contents.PointerCaptureLost += (_, _) => Release();
        }

        void Drag()
        {
            GetCursorPos(out var now);
            var (dx, dy) = (now.X - _grabbed.X, now.Y - _grabbed.Y);
            if (!_torn)
            {
                if (Math.Abs(dx) + Math.Abs(dy) < Pixels(Tear)) return;
                _torn = true;
                TearOff(_start);
            }
            var to = _start with { X = _start.X + dx, Y = _start.Y + dy, Height = _float!.Place.Height };
            // 元の所の近くでは吸い付き、頁の側も場所を空けて待つ
            var home = HasHome ? Dock() : to;
            var near = HasHome && Math.Abs(to.X - home.X) < Pixels(Near) && Math.Abs(to.Y - home.Y) < Pixels(Near);
            if (near != _stuck)
            {
                _stuck = near;
                OpenSlot(near);
            }
            _float.Place = near ? to with { X = home.X, Y = home.Y } : to;
        }

        void LetGo()
        {
            if (!_dragging) return;
            _dragging = false;
            if (!_torn || !Floating) return;
            if (_stuck) page.DispatcherQueue.TryEnqueue(() => Settle(fold: false));
            else _lastPlace = _float!.Place;
        }

        public void PreviewDrag(int dx, int dy)
        {
            (_torn, _stuck) = (Floating, false);
            _start = Floating ? _float!.Place : Dock();
            GetCursorPos(out var now);
            _grabbed = new(now.X - dx, now.Y - dy);
            _dragging = true;
            Drag();
            LetGo();
        }

        // ---- 窓をなめらかに動かす ----

        EventHandler<object>? _glide;

        void StopGlide()
        {
            if (_glide is null) return;
            CompositionTarget.Rendering -= _glide;
            _glide = null;
        }

        void Glide(RectInt32 from, RectInt32 to, Action? then)
        {
            StopGlide();
            if (!Motion.AnimationsEnabled)
            {
                _float!.Place = to;
                then?.Invoke();
                return;
            }
            var clock = System.Diagnostics.Stopwatch.StartNew();
            _glide = (_, _) =>
            {
                var t = Math.Min(1, clock.Elapsed.TotalMilliseconds / MoveMs);
                var e = 1 - Math.Pow(1 - t, 3);
                int Mix(int a, int b) => (int)Math.Round(a + (b - a) * e);
                _float!.Place = new(Mix(from.X, to.X), Mix(from.Y, to.Y), Mix(from.Width, to.Width), Mix(from.Height, to.Height));
                if (t < 1) return;
                StopGlide();
                then?.Invoke();
            };
            CompositionTarget.Rendering += _glide;
        }
    }

    [StructLayout(LayoutKind.Sequential)] struct Area { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")] static extern bool ClientToScreen(IntPtr window, ref PointInt32 point);
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr window, out Area area);
    [DllImport("user32.dll")] static extern bool GetCursorPos(out PointInt32 point);
}

/// <summary>切り離した見本の窓。題の帯（ground はその下に敷く絵）と、頁から移ってきた中身だけ。パネルの持ち物なので、パネルのすぐ手前に居続け、一緒に最小化される。</summary>
public sealed partial class SampleFloat : Window
{
    public const double Bar = 38;

    public Grid Root { get; }
    public Grid TitleRow { get; }
    public StackPanel Marks { get; } = new() { Orientation = Orientation.Horizontal, HorizontalAlignment = HorizontalAlignment.Right, Margin = new Thickness(0, 0, 4, 0) };
    public Grid Body { get; } = new();

    public SampleFloat(IntPtr owner, string name, Canvas ground)
    {
        Title = $"kasane の{name}";
        Microsoft.UI.Xaml.Shapes.Rectangle Box(double at, bool filled) => new()
        {
            Width = 10, Height = 10, Margin = new Thickness(at, at, 0, 0), HorizontalAlignment = HorizontalAlignment.Left, VerticalAlignment = VerticalAlignment.Top,
            Stroke = filled ? null : Look.Brush("Text3Brush"), StrokeThickness = 1, Fill = filled ? Look.Brush("Text1Brush") : null,
        };
        var named = new Grid
        {
            IsHitTestVisible = false,
            Children =
            {
                new Grid { Width = 14, Height = 14, Margin = new Thickness(14, 0, 0, 0), HorizontalAlignment = HorizontalAlignment.Left, Children = { Box(0, false), Box(4, true) } },
                new TextBlock { Text = name, FontSize = 13, Margin = new Thickness(40, 0, 0, 0), VerticalAlignment = VerticalAlignment.Center, Foreground = Look.Brush("Text2Brush") },
            },
        };
        TitleRow = new Grid
        {
            Height = Bar, Background = new SolidColorBrush(Microsoft.UI.Colors.Transparent),
            Children = { named, Marks },
        };
        // 縦長の見本の窓は、3 つの印でいっぱいになる
        TitleRow.SizeChanged += (_, e) => named.Visibility = e.NewSize.Width < 220 ? Visibility.Collapsed : Visibility.Visible;
        Grid.SetRow(Body, 1);
        Root = new Grid
        {
            Background = Look.Brush("MiniWindowBrush"),
            RowDefinitions = { new RowDefinition { Height = GridLength.Auto }, new RowDefinition() }, Children = { ground, TitleRow, Body },
        };
        Content = Root;
        _handle = WinRT.Interop.WindowNative.GetWindowHandle(this);
        SetWindowLongPtr(_handle, -8 /* 持ち主 */, owner);
        if (AppWindow.Presenter is Microsoft.UI.Windowing.OverlappedPresenter presenter)
        {
            presenter.IsResizable = presenter.IsMaximizable = presenter.IsMinimizable = false;
            presenter.SetBorderAndTitleBar(true, false);
        }
        AppWindow.IsShownInSwitchers = false;
        WindowGround.Paint(this, () => Look.Brush("MiniWindowBrush") is SolidColorBrush { Color: var color } ? color : Look.ContentColor());
    }

    RectInt32 _place;

    /// <summary><see cref="Place"/> の大きさを測った倍率（パネルのある画面の拡大率。1 が 100%）。</summary>
    public double Unit { get; set; } = 1;

    /// <summary>
    /// 中身の場所と大きさ（画面の画素。大きさはパネルのある画面の拡大率で測った値で、拡大率の違う画面に出たら、そこの大きさに直して置く）。
    /// 窓には見えない縁が付くので、その分だけ大きく置く。
    /// </summary>
    public RectInt32 Place
    {
        get => _place;
        set
        {
            _place = value;
            var dpi = GetDpiForWindow(_handle);
            Put();
            if (GetDpiForWindow(_handle) != dpi) Put(); // 拡大率の違う画面へ移った

            void Put()
            {
                var zoom = Unit > 0 ? GetDpiForWindow(_handle) / 96.0 / Unit : 1;
                var inside = new PointInt32(0, 0);
                ClientToScreen(_handle, ref inside);
                var (left, top) = (inside.X - AppWindow.Position.X, inside.Y - AppWindow.Position.Y);
                var (wide, tall) = (AppWindow.Size.Width - AppWindow.ClientSize.Width, AppWindow.Size.Height - AppWindow.ClientSize.Height);
                AppWindow.MoveAndResize(new(value.X - left, value.Y - top, (int)Math.Round(value.Width * zoom) + wide, (int)Math.Round(value.Height * zoom) + tall));
            }
        }
    }

    readonly IntPtr _handle;
    [DllImport("user32.dll")] static extern uint GetDpiForWindow(IntPtr window);
    [DllImport("user32.dll")] static extern bool ClientToScreen(IntPtr window, ref PointInt32 point);

    [DllImport("user32.dll")] static extern nint SetWindowLongPtr(IntPtr window, int index, nint value);
}
