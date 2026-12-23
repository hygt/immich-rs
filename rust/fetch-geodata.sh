#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
mkdir -p geodata
cd geodata
if [[ ! -f cities500.txt ]]; then
  curl -fsSL -o cities500.zip https://download.geonames.org/export/dump/cities500.zip
  unzip -o -q cities500.zip
  rm -f cities500.zip
fi
[[ -f admin1CodesASCII.txt ]] || curl -fsSL -o admin1CodesASCII.txt https://download.geonames.org/export/dump/admin1CodesASCII.txt
[[ -f admin2Codes.txt ]] || curl -fsSL -o admin2Codes.txt https://download.geonames.org/export/dump/admin2Codes.txt
[[ -f countryInfo.txt ]] || curl -fsSL -o countryInfo.txt https://download.geonames.org/export/dump/countryInfo.txt
[[ -f ne_10m_admin_0_countries.geojson ]] || curl -fsSL -o ne_10m_admin_0_countries.geojson https://raw.githubusercontent.com/nvkelso/natural-earth-vector/master/geojson/ne_10m_admin_0_countries.geojson
