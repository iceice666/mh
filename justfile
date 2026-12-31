# Build mh.app and open it (only on macOS)
app: bundle
    open target/mh.app

# Build target/mh.app (only on macOS)
bundle:
    nix develop --command packaging/macos/bundle.sh

# Everything that CI checks
check:
    nix develop --command ci/check.sh
