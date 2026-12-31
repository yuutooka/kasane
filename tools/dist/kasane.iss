; kasane のインストーラー（Inno Setup 7 x64）。組み立ての build.ps1 が /D で中身の場所と版を渡す。
;   ユーザーごとに入れる（管理者の許可は要らない）: %LOCALAPPDATA%\Programs\kasane
;   スタートメニューの「kasane」は操作パネルを開き、本体も起動する（--start）
;   設定・翻訳メモリ（%USERPROFILE%\.kasane）は入れる物ではないので、消すときも残す
;   同じ setup.exe の古い版があれば上書きで更新し、MSI 版なら旧版を削除してから入れる
;   入れ終わりに英語の OCR を確かめ、無ければ入れるかを聞く（入れるときだけ管理者の許可）

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef Commit
  #define Commit "dev"
#endif
#ifndef StageDir
  #error StageDir を /DStageDir=... で渡す（build.ps1）
#endif
#ifndef OutputDir
  #define OutputDir "."
#endif
#ifndef OutputName
  #define OutputName "kasane-setup"
#endif

[Setup]
SetupArchitecture=x64
; AppId は変えない（変えると、前の版の上書き・アンインストールの登録が別の物になる）
AppId={{6F0B7A52-3C1E-4D8B-9A47-2E5C0B1D8F63}
AppName=kasane
AppVersion={#AppVersion}
AppVerName=kasane {#AppVersion}（{#Commit}）
AppPublisher=kasane
VersionInfoVersion={#AppVersion}.0
DefaultDirName={autopf}\kasane
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.19041
OutputDir={#OutputDir}
OutputBaseFilename={#OutputName}
UninstallDisplayIcon={app}\panel\kasane-panel.exe
UninstallDisplayName=kasane
WizardStyle=modern
Compression=lzma2/fast
SolidCompression=yes
; 更新の確認と終了は PrepareToInstall。ファイルがほかで使われているときは Restart Manager も使う。
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "ja"; MessagesFile: "compiler:Languages\Japanese.isl"

[Tasks]
Name: "desktopicon"; Description: "デスクトップにアイコンを作る"; Flags: unchecked

[InstallDelete]
; 更新のとき、前の版にだけあったパネルの部品を残さない（models は、使う人が足した物があるかもしれないので触らない）
Type: filesandordirs; Name: "{app}\panel"

[Files]
Source: "{#UpdateDll}"; DestName: "kasane_update.dll"; Flags: dontcopy
Source: "{#StageDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\kasane"; Filename: "{app}\panel\kasane-panel.exe"; Parameters: "--start"; WorkingDir: "{app}\panel"; Comment: "画面の英語に日本語訳を重ねる"
Name: "{autodesktop}\kasane"; Filename: "{app}\panel\kasane-panel.exe"; Parameters: "--start"; WorkingDir: "{app}\panel"; Tasks: desktopicon

[Run]
Filename: "{app}\panel\kasane-panel.exe"; Parameters: "--start"; Description: "kasane を開く"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
Type: dirifempty; Name: "{app}"

[Code]
function KasaneSetup(Owner: HWND; Path, Target: String; Silent: Integer): Integer;
  external 'KasaneSetup@files:kasane_update.dll stdcall setuponly';

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  case KasaneSetup(WizardForm.Handle, ExpandConstant('{app}'), '{#AppVersion}', Ord(WizardSilent)) of
    0: Result := '';
    1: Result := '更新を取り消しました。';
    2: Result := 'kasane の本体と操作パネルを終了してから、もう一度お試しください。';
    3: Result := '以前の kasane を削除できませんでした。Windows の「インストールされているアプリ」を確認してください。';
    4: Result := '以前の kasane の登録を確認できません。インストール先と種類を確認してください。';
    else Result := '更新を中止しました。';
  end;
end;

// インストール先の kasane.exe と kasane-panel.exe だけを止める。
// データフォルダーを共有する別の kasane に quit が届かないよう、実行パスで判定する。
procedure StopKasane();
var
  Locator, Service, Procs, P: Variant;
  I: Integer;
  AppDir, Path: String;
begin
  AppDir := Lowercase(AddBackslash(ExpandConstant('{app}')));
  try
    Locator := CreateOleObject('WbemScripting.SWbemLocator');
    Service := Locator.ConnectServer('.', 'root\CIMV2');
    Procs := Service.ExecQuery('SELECT ProcessId, ExecutablePath FROM Win32_Process WHERE Name = ''kasane.exe'' OR Name = ''kasane-panel.exe''');
    for I := 0 to Procs.Count - 1 do
    begin
      P := Procs.ItemIndex(I);
      if not VarIsNull(P.ExecutablePath) then
      begin
        Path := Lowercase(P.ExecutablePath);
        if Copy(Path, 1, Length(AppDir)) = AppDir then
        begin
          Log('止める: ' + P.ExecutablePath);
          P.Terminate();
        end;
      end;
    end;
  except
    Log('kasane の止め方を調べられない: ' + GetExceptionMessage);
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then StopKasane();
end;

{ 英語の OCR が入っているか（Windows PowerShell 5.1 の WinRT で AvailableRecognizerLanguages を見る） }
function HasEnglishOcr(): Boolean;
var
  OutFile: String;
  Lines: AnsiString;
  Code: Integer;
begin
  Result := True;  { 確かめられなければ、聞かない }
  OutFile := ExpandConstant('{tmp}\ocr.txt');
  if Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
      '-NoProfile -NonInteractive -Command "[void][Windows.Media.Ocr.OcrEngine,Windows.Foundation,ContentType=WindowsRuntime]; ' +
      '$l = [Windows.Media.Ocr.OcrEngine]::AvailableRecognizerLanguages | ForEach-Object { $_.LanguageTag }; ' +
      '$(if ($l -match ''^en'') { ''yes'' } else { ''no'' }) | Set-Content -Encoding ascii ''' + OutFile + '''"',
      '', SW_HIDE, ewWaitUntilTerminated, Code) and LoadStringFromFile(OutFile, Lines) then
    Result := Pos('no', Lines) <> 1;
  Log('英語の OCR: ' + Lines);
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  Code: Integer;
begin
  if (CurStep = ssPostInstall) and not WizardSilent() and not HasEnglishOcr() then
  begin
    if MsgBox('英語の文字認識（OCR）が入っていません。画面の絵の英語（ゲーム・画像など）を読むのに使います。' + #13#10 + #13#10 +
        '今入れますか？（Windows の機能を足すので、管理者の許可を求められます。数分かかります）' + #13#10 +
        'あとで入れるときは、設定 > 時刻と言語 > 言語と地域 で「英語（米国）」を追加してください。',
        mbConfirmation, MB_YESNO) = IDYES then
    begin
      if not ShellExec('runas', ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
          '-NoProfile -Command "Add-WindowsCapability -Online -Name Language.OCR~~~en-US~0.0.1.0; Start-Sleep 2"',
          '', SW_SHOW, ewWaitUntilTerminated, Code) then
        MsgBox('入れられませんでした（許可されなかったか、失敗しました）。あとで設定から英語を追加してください。', mbInformation, MB_OK)
      else if not HasEnglishOcr() then
        MsgBox('まだ英語の OCR が見つかりません。Windows を再起動してから kasane を開き直してください。', mbInformation, MB_OK);
    end;
  end;
end;
