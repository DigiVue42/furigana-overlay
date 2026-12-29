#!/usr/bin/env bash
# Downloads the open data that `cargo run -p xtask --release` turns into assets/.
# You only need this to refresh the dictionaries; the built assets are included.
# Needs: curl, tar, unzip, xz, python3, and `apt-get download` for the IPADIC lexicon.
set -euo pipefail
out="${1:-sources}"
mkdir -p "$out"
cd "$out"

npm_package() { # name, folder
  local url
  url=$(curl -fsS "https://registry.npmjs.org/${1/\//%2f}/latest" |
    python3 -c 'import json,sys; print(json.load(sys.stdin)["dist"]["tarball"])')
  mkdir -p "$2"
  curl -fsSL "$url" | tar xz -C "$2" --strip-components=1
}

pypi_url() { # name, version, file suffix
  curl -fsS "https://pypi.org/pypi/$1/$2/json" |
    python3 -c 'import json,sys; print(next(u["url"] for u in json.load(sys.stdin)["urls"] if u["filename"].endswith(sys.argv[1])))' "$3"
}

# Words with English, Korean and Vietnamese meanings (CC BY-SA 4.0).
npm_package @langle/ja langle-ja
npm_package @langle/ja-en langle-en
npm_package @langle/ja-ko langle-ko
npm_package @langle/ja-vi langle-vi

# Old, traditional and simplified forms of kanji: OpenCC (Apache 2.0).
npm_package opencc-data opencc

# Example sentences: Tanaka Corpus / Tatoeba (CC BY 2.0 FR).
curl -fsSL https://static.crates.io/crates/tanaka/tanaka-0.1.0.crate |
  tar xz --strip-components=1 tanaka-0.1.0/examples.utf.xz
xz -df examples.utf.xz

# Single-kanji data: KANJIDIC2 (CC BY-SA 4.0).
curl -fsSL "$(pypi_url jamdict-data 1.5 .tar.gz)" |
  tar xz --strip-components=2 jamdict_data-1.5/jamdict_data/jamdict.db.xz
xz -df jamdict.db.xz

# Text detection and recognition models: PP-OCRv6 small (Apache 2.0).
curl -fsSL -o rapidocr.whl "$(pypi_url rapidocr 3.10.1 .whl)"
unzip -qoj rapidocr.whl 'rapidocr/models/PP-OCRv6_*_small.onnx'

# Morphological lexicon: MeCab IPADIC.
apt-get download mecab-ipadic
dpkg-deb -x mecab-ipadic_*.deb ipadic-deb
mv ipadic-deb/usr/share/mecab/dic/ipadic ipadic
rm -rf ipadic-deb rapidocr.whl ./*.deb
