# Generates keep_vectors.json from the Python client (upstream pirateface_cli src/), pure modules only:
#   python3 -I tests/fixtures/keep_vectors.py PATH/TO/pirateface_cli/src > tests/fixtures/keep_vectors.json
"""Known-answer vectors from the Python reference (pure modules only; libtorrent stubbed for bencode)."""
import sys, types, hashlib, json
sys.path.insert(0, sys.argv[1])
lt = types.ModuleType("libtorrent")
def bencode(x):
    assert isinstance(x, bytes)
    return str(len(x)).encode() + b":" + x
lt.bencode = bencode
sys.modules["libtorrent"] = lt
import importlib
src = sys.argv[1] + "/pirateface"
for name, path in [("pirateface", src), ("pirateface.keep", src + "/keep"), ("pirateface.client", src + "/client")]:
    m = types.ModuleType(name); m.__path__ = [path]; sys.modules[name] = m
files = types.ModuleType("pirateface.client.files"); files.real_files = None; sys.modules["pirateface.client.files"] = files
key = importlib.import_module("pirateface.keep.key")
ed25519 = importlib.import_module("pirateface.keep.ed25519")
record = importlib.import_module("pirateface.keep.record")

# RFC 8032 signing (reference algorithm) on top of the module's own point arithmetic.
P = 2**255 - 19
L = 2**252 + 27742317777372353535851937790883648493
def sign(seed, msg):
    h = hashlib.sha512(seed).digest()
    a = int.from_bytes(h[:32], "little"); a &= (1 << 254) - 8; a |= 1 << 254
    pk = ed25519._public_key(a)
    r = int.from_bytes(hashlib.sha512(h[32:] + msg).digest(), "little") % L
    R = ed25519._public_key(r)
    k = int.from_bytes(hashlib.sha512(R + pk + msg).digest(), "little") % L
    S = (r + k * a) % L
    return R + S.to_bytes(32, "little")

# RFC 8032 test 1 self-check of the signer.
s1 = bytes.fromhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
assert ed25519.keypair(s1)[1].hex() == "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
assert sign(s1, b"").hex().startswith("e5564300c360ac72")

out = {}
for r in ["Qwen/Qwen3-0.6B", " https://HuggingFace.co/meta-llama/Llama-3.1-8B/ ", "a/b"]:
    n = key.normalize(r); seed = key.repo_seed(n); sk, pk = ed25519.keypair(seed)
    msg = b"4:salt10:pf-keep/v13:seqi7e1:v" + bencode(b'{"v":1}')
    out[r] = dict(norm=n, seed=seed.hex(), pk=pk.hex(), target=key.target(pk), sig7=sign(seed, msg).hex())
for bad in ["Qwen", "a/b/c", "-a/b", "https://huggingface.co/"]:
    try: key.normalize(bad); out[bad] = "ok?"
    except ValueError as e: out[bad] = str(e)

repo = "qwen/qwen3-0.6b"
e1 = {"ih": "a"*40, "ih2": "b"*64, "n": "Qwen3 0.6B é", "sz": 1503300328, "f": 10, "at": 1765000000, "note": "hi"}
out["merge_empty"] = record.merge(b"", repo, e1).decode()
others = [{"ih": "%040x" % i, "n": "x"*200, "at": 1765000000 - i} for i in range(1, 7)]
stored = record._encode(repo, others + [{"ih": "a"*40, "at": 5}, {"bad": 1}, {"ih": "A"*40}, {"ih": "", "at": 3}])
out["e1"] = e1
out["stored"] = stored.decode()
out["merge_full"] = record.merge(stored, repo, e1).decode()
out["merge_big"] = record.merge(b"", repo, {"ih": "c"*40, "n": "y"*255, "at": 1, "note": "z"*80}).decode()
try: record.merge(b"", "r"*96 + "/" + "s"*96, {"ih": "c"*40, "n": "\u0001"*255, "note": "q"*80})
except ValueError as e: out["merge_too_big"] = str(e)
odd = b'{"v":true,"repo":"qwen/qwen3-0.6b","t":[{"ih":"","at":3},{"ih2":"' + b"d"*64 + b'","sz":true},{"ih2":"' + b"d"*64 + b'","f":0,"x":1},{"ih":null},{"ih":"' + b"e"*40 + b'","n":"' + b"\xc3\xa9"*256 + b'"}]}'
out["odd"] = odd.decode()
out["entries_odd"] = record.entries(odd, repo)
out["magnet"] = record.magnet_of({"ih": "a"*40, "ih2": "b"*64, "n": "Qwen 3/x_y.z~ é&"})
# BEP 44 test vector 2 key check
bsk = bytes.fromhex("e06d3183d14159228433ed599221b80bd0a5ce8352e4bdf0262f76786ef1c74db7e7a9fea2c0eb269d61e3b38e450a22e754941ac78479d6c54e1faf6037881d")
out["bep44_pk"] = ed25519._public_key(int.from_bytes(bsk[:32], "little")).hex()
out["bep44_target_salt"] = hashlib.sha1(bytes.fromhex(out["bep44_pk"]) + b"foobar").hexdigest()
out["bep44_target"] = hashlib.sha1(bytes.fromhex(out["bep44_pk"])).hexdigest()
print(json.dumps(out, indent=1, ensure_ascii=False))
