"""配布パッケージの内容をステージングし、zip を作る。通常は build.ps1 から呼び出す。
使い方（リポジトリの直下で）:
  python -X utf8 tools/dist/preview/pack.py <作業フォルダー> <kasane.exe> <パネルのビルド出力> <モデルなどの取得先> <zip の名前>
出力: <作業フォルダー>/stage/kasane（setup.exe・MSI の元）と、それに portable.txt を足した zip。"""
import hashlib,json,os,re,shutil,subprocess,sys,zipfile
from pathlib import Path
out,exe,panel,src,name=*map(Path,sys.argv[1:5]),sys.argv[5]
here=Path(__file__).resolve().parent;dist=here.parent
st=out/'stage/kasane'
assert not st.exists(),f'既に存在します: {st}'
st.mkdir(parents=True)
shutil.copyfile(exe,st/'kasane.exe');shutil.copytree(panel,st/'panel')
for f in json.loads((here/'models.json').read_text(encoding='utf-8-sig'))['files']:
    d=st/f['path'];d.parent.mkdir(parents=True,exist_ok=True);shutil.copyfile(src/f.get('from',f['path']),d)
    assert hashlib.sha256(d.read_bytes()).hexdigest()==f['sha256'],f['path']
text=lambda p:b'\xef\xbb\xbf'+p.read_text(encoding='utf-8-sig').replace('\r\n','\n').replace('\n','\r\n').encode()
for a in (here/'README.txt',here/'LICENSE.txt',dist/'THIRD-PARTY.txt'):(st/a.name).write_bytes(text(a))
subprocess.run([sys.executable,'-X','utf8',str(dist/'licenses.py'),str(st/'licenses'),str(panel),str(src/'onnxruntime')],check=True)
files=sorted(p for p in st.rglob('*') if p.is_file())
bad=[p for p in files if re.search(r'(?i)(^data$|\.jsonl$|settings\.json$|status\.json$|command\.json$|\.log$|\.pdb$|panel-winui\.json$)',p.name) or 'data' in p.relative_to(st).parts]
assert not bad,bad
# 個人名と API キーの混入を検査する。照合する名前は、ローカルにだけ置く private-names.txt と、ビルドしたユーザー名（CI の runneradmin は対象外）
names=dist/'private-names.txt'
who=names.read_text(encoding='utf-8').split() if names.exists() else []
local_user=os.environ.get('USERNAME') if not os.environ.get('GITHUB_ACTIONS') else None
pats=[(w.lower().encode(c),0) for w in who for c in ('utf-8','utf-16-le')]
if local_user:
    pats.extend((local_user.lower().encode(c),len('a'.encode(c))) for c in ('utf-8','utf-16-le'))

def name_hit(low,w,width):
    # 外部 DLL の英字の識別子の途中に手元の短いユーザー名が現れることがある。
    # パスや独立した名前は検出し、同じ DLL の後続の一致も調べる。明示した非公開名は常に部分一致。
    i=low.find(w)
    while i>=0 and width:
        j=i+len(w)
        left,right=low[max(0,i-width):i],low[j:j+width]
        if not all(len(s)==width and s[:1].isalpha() and not any(s[1:]) for s in (left,right)):
            break
        i=low.find(w,i+1)
    return i>=0
key=re.compile(rb'(?<![\w-])(?:sk-[A-Za-z0-9_-]{20,}|gh[pousr]_[A-Za-z0-9]{20,}|hf_[A-Za-z0-9]{20,}|AIza[\w-]{30,}|[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}:fx)')
found=[]
for p in files:
    b=p.read_bytes();low=b.lower()
    external=p.name in ('onnxruntime.dll','Microsoft.Windows.SDK.NET.dll','System.Data.Common.dll')
    for w,width in pats:
        if name_hit(low,w,width if external else 0):found.append(('名前',str(p.relative_to(st))))
    if key.search(b):found.append(('鍵',str(p.relative_to(st))))
assert not found,found
with zipfile.ZipFile(out/name,'w',zipfile.ZIP_DEFLATED,compresslevel=9) as f:
    for p in files:f.write(p,'kasane/'+p.relative_to(st).as_posix())
    f.writestr('kasane/portable.txt',text(dist/'portable.txt'),zipfile.ZIP_DEFLATED)
print(len(files)+1,'files',(out/name).stat().st_size,'bytes')
