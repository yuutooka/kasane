"""配布パッケージの licenses フォルダーを、ローカルのパッケージに含まれる原文から作る。
使い方: python -X utf8 tools/dist/licenses.py <出力> <パネルのビルド出力> <ONNX Runtime の LICENSE があるフォルダー>   （リポジトリの直下で）
.NET のバージョンは、ビルド出力の kasane-panel.runtimeconfig.json から読む。
DirectML の文（Microsoft.AI.DirectML 1.15.4）は、パッケージが 200 MB あるので、リポジトリに置いた物を写す。"""
import json,os,re,shutil,subprocess,sys
from pathlib import Path
out,panel,ort=map(Path,sys.argv[1:4]);out.mkdir(parents=True,exist_ok=True)
kept=Path('docs/public/licenses') if Path('docs/public').exists() else Path('licenses')
home=Path.home();nuget=home/'.nuget/packages'
c=json.loads((panel/'kasane-panel.runtimeconfig.json').read_text(encoding='utf-8-sig'))['runtimeOptions']
net=next(f['version'] for f in c['includedFrameworks'] if f['name']=='Microsoft.NETCore.App')
sdk=re.search(r'Microsoft\.WindowsAppSDK" Version="([^"]+)',next(Path('panel-winui').glob('*.csproj')).read_text(encoding='utf-8'))[1]
def newest(p):return sorted((nuget/p).iterdir(),key=lambda x:[int(n) for n in re.findall(r'\d+',x.name)])[-1]
rt=nuget/'microsoft.netcore.app.runtime.win-x64'/net
for name,src in {
 'dotnet-LICENSE.txt':rt/'LICENSE.TXT','dotnet-THIRD-PARTY-NOTICES.txt':rt/'THIRD-PARTY-NOTICES.TXT',
 'dotnet-library-license.txt':Path(os.environ['ProgramFiles'])/'dotnet/LICENSE.txt',
 'WindowsAppSDK-license.txt':nuget/'microsoft.windowsappsdk'/sdk/'license.txt','WindowsAppSDK-NOTICE.txt':nuget/'microsoft.windowsappsdk'/sdk/'NOTICE.txt',
 'WindowsML-license.txt':newest('microsoft.windowsappsdk.ml')/'license.txt',
 'WebView2-LICENSE.txt':newest('microsoft.web.webview2')/'LICENSE.txt','WebView2-NOTICE.txt':newest('microsoft.web.webview2')/'NOTICE.txt',
 'onnxruntime-LICENSE.txt':ort/'LICENSE','onnxruntime-ThirdPartyNotices.txt':ort/'ThirdPartyNotices.txt',
 'DirectML-LICENSE.txt':kept/'DirectML-LICENSE.txt','DirectML-ThirdPartyNotices.txt':kept/'DirectML-ThirdPartyNotices.txt',
 'Apache-2.0.txt':kept/'Apache-2.0.txt',
}.items():shutil.copyfile(src,out/name)
rows=subprocess.run(['cargo','tree','--locked','-e','normal','--prefix','none','--target','x86_64-pc-windows-msvc','-f','{p}|{l}'],check=True,stdout=subprocess.PIPE,encoding='utf-8').stdout.splitlines()
crates=sorted({tuple(re.sub(r' \((?:\*|proc-macro)\)','',r).split('|')) for r in rows if r.strip() and not r.startswith('kasane ')})
reg=next((home/'.cargo/registry/src').iterdir());texts={};missing=[]
for name,lic in crates:
    n,v=name.split(' v');d=reg/f'{n}-{v.split()[0]}'
    fs=[f for f in sorted(d.iterdir()) if re.match(r'(?i)(licen[sc]e|copying|unlicense|notice|copyright)',f.name) and f.is_file()]
    fs=[f for f in fs if 'apache' not in f.name.lower()] or fs
    if not fs:missing.append(name)
    for f in fs:texts.setdefault(f.read_text(encoding='utf-8',errors='replace').replace('\r\n','\n').strip(),[]).append(name)
o=['kasane.exe に組み込んだ Rust の部品と、そのライセンス','','Rust の標準ライブラリ（The Rust Project Contributors）: MIT OR Apache-2.0','']
o+=[f'{a}: {b}' for a,b in crates]
o+=['','選べる物は MIT（無ければ書いてある物）で使っています。Apache-2.0 の全文は Apache-2.0.txt にあります。']
for t,ns in texts.items():o+=['','-'*100,'、'.join(dict.fromkeys(ns)),'-'*100,'',t]
(out/'rust-crates.txt').write_text('\n'.join(o)+'\n',encoding='utf-8')
print(len(crates),'crates; ライセンス文なし:',missing)
