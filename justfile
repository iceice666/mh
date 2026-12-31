# Build mh.app and open it (only on macOS)
app: bundle
    open target/mh.app

# Build target/mh.app (only on macOS)
bundle:
    nix develop --command packaging/macos/bundle.sh

# Build and launch the separate Needs You app (only on macOS)
native:
    nix develop --command packaging/macos/bundle.sh dev native
    open target/mh-native.app

# Everything that CI checks
check:
    nix develop --command ci/check.sh
