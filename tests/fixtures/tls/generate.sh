#!/bin/sh
# Regenerates the test CA and the localhost certificate in this folder with
# OpenSSL 3. See README.md here for why each choice is made.
set -eu

cd "$(dirname "$0")"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# The CA: P-256, valid for 100 years. Its key is thrown away.
openssl ecparam -name prime256v1 -genkey -noout -out "$work/ca-ec.key"
openssl pkcs8 -topk8 -nocrypt -in "$work/ca-ec.key" -out "$work/ca.key"
openssl req -x509 -new -sha256 -key "$work/ca.key" -days 36500 \
    -subj "/CN=Goose test CA" \
    -addext "basicConstraints=critical,CA:TRUE" \
    -addext "keyUsage=critical,keyCertSign,cRLSign" \
    -addext "subjectKeyIdentifier=hash" \
    -out ca.pem

# The localhost certificate: P-256, valid for 825 days, the most Apple's
# verifier accepts for a TLS server certificate from a private CA.
openssl ecparam -name prime256v1 -genkey -noout -out "$work/localhost-ec.key"
openssl pkcs8 -topk8 -nocrypt -in "$work/localhost-ec.key" -out localhost.key
openssl req -new -sha256 -key localhost.key -subj "/CN=localhost" \
    -out "$work/localhost.csr"
cat >"$work/localhost.ext" <<'EOF'
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature
extendedKeyUsage=serverAuth
subjectAltName=DNS:localhost,IP:127.0.0.1
subjectKeyIdentifier=hash
authorityKeyIdentifier=keyid
EOF
openssl x509 -req -sha256 -in "$work/localhost.csr" \
    -CA ca.pem -CAkey "$work/ca.key" -CAcreateserial \
    -CAserial "$work/ca.srl" -days 825 \
    -extfile "$work/localhost.ext" -out localhost.pem

openssl verify -CAfile ca.pem localhost.pem
openssl x509 -in localhost.pem -noout -enddate
