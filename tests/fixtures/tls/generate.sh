#!/bin/sh
# Regenerates the test CA and the localhost certificate in this folder with
# OpenSSL 3 or later (not LibreSSL); set OPENSSL to the binary if the first
# openssl on PATH is not one. See README.md here for why each choice is made.
# All three files are made and checked in a temporary folder first, so a
# failure leaves the fixtures as they were.
set -eu

openssl=${OPENSSL:-openssl}
case $("$openssl" version) in
OpenSSL\ [3-9].*) ;;
*)
    echo "$openssl is $("$openssl" version); OpenSSL 3 or later is needed" >&2
    exit 1
    ;;
esac

cd "$(dirname "$0")"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# The CA: P-256, valid for 100 years. Its key is thrown away.
"$openssl" genpkey -algorithm EC -pkeyopt ec_paramgen_curve:prime256v1 \
    -pkeyopt ec_param_enc:named_curve \
    -out "$work/ca.key"
"$openssl" req -x509 -new -sha256 -key "$work/ca.key" -days 36500 \
    -subj "/CN=Goose test CA" \
    -addext "basicConstraints=critical,CA:TRUE" \
    -addext "keyUsage=critical,keyCertSign,cRLSign" \
    -addext "subjectKeyIdentifier=hash" \
    -out "$work/ca.pem"

# The localhost certificate: P-256, valid for 825 days, the most Apple's
# verifier accepts for a TLS server certificate from a private CA.
"$openssl" genpkey -algorithm EC -pkeyopt ec_paramgen_curve:prime256v1 \
    -pkeyopt ec_param_enc:named_curve \
    -out "$work/localhost.key"
"$openssl" req -new -sha256 -key "$work/localhost.key" -subj "/CN=localhost" \
    -out "$work/localhost.csr"
cat >"$work/localhost.ext" <<'EOF'
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature
extendedKeyUsage=serverAuth
subjectAltName=DNS:localhost,IP:127.0.0.1
subjectKeyIdentifier=hash
authorityKeyIdentifier=keyid
EOF
"$openssl" x509 -req -sha256 -in "$work/localhost.csr" \
    -CA "$work/ca.pem" -CAkey "$work/ca.key" -CAcreateserial \
    -CAserial "$work/ca.srl" -days 825 \
    -extfile "$work/localhost.ext" -out "$work/localhost.pem"

"$openssl" verify -CAfile "$work/ca.pem" "$work/localhost.pem"
# rustls reads only keys that name their curve.
for key in "$work/ca.key" "$work/localhost.key"; do
    "$openssl" pkey -in "$key" -noout -text | grep -q "ASN1 OID: prime256v1"
done

# Only now replace the fixtures.
mv "$work/ca.pem" ca.pem
mv "$work/localhost.key" localhost.key
mv "$work/localhost.pem" localhost.pem
"$openssl" x509 -in localhost.pem -noout -enddate
