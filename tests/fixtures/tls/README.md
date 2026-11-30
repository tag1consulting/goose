# Test TLS fixtures

- `ca.pem`: the test CA, `CN=Goose test CA`. No system trusts it. Its key is
  not kept.
- `localhost.pem`: the certificate the test TLS server in
  `tests/common/tls_server.rs` presents, for `localhost` and `127.0.0.1`,
  signed by the test CA.
- `localhost.key`: that certificate's private key (PKCS#8), which the server
  signs its handshakes with.

**`localhost.pem` expires on 2029-03-04** (the CA on 2126-11-06). Regenerate
before then, from the repository root, with OpenSSL 3 or later:

```bash
tests/fixtures/tls/generate.sh
```

macOS ships LibreSSL as `/usr/bin/openssl`, which writes EC keys rustls cannot
read, so the script refuses it; point `OPENSSL` at another binary, such as
Homebrew's: `OPENSSL=$(brew --prefix openssl)/bin/openssl tests/fixtures/tls/generate.sh`.
The script replaces the fixtures only once all three are made and checked.
Then commit all three files and update the expiry date above.

## Why the certificate looks the way it does

On macOS the platform verifier (Security.framework) rejects a TLS server
certificate that breaks Apple's rules with "certificate is not standards
compliant" (-67901), before it checks whether the issuer is trusted. Tests such
as `client::tests::user_clients_refuse_what_reqwest_refuses` need the issuer
check to be what fails, so `localhost.pem` keeps every rule:

- valid for at most 825 days, Apple's limit for a certificate from a private
  CA (the 398 day limit is for publicly trusted CAs); a certificate valid for
  826 days or more is refused as not standards compliant;
- the host names in subjectAltName, not only in the common name;
- the serverAuth extended key usage;
- a P-256 key and SHA-256 signatures (no RSA key under 2048 bits, no SHA-1).

The CA is not held to the validity limit, so it is valid for 100 years.
