# Pre-built GitHub Release metadata consumed by flake.nix (`driveway-bin`).
# After pushing a tagged release (e.g. v0.1.0), update this file with:
#   ./scripts/update-release-nix.sh <owner/repo> v0.1.0
{
  version = "0.1.1";
  repo = "cbr9/driveway";
  assets = {
    x86_64-linux = {
      artifact = "driveway-0.1.1-x86_64-unknown-linux-gnu.tar.gz";
      hash = "sha256-UL1LGSPHxyXoW5orVjJPROWTj1ctqhHSNngp0YrzemM=";
    };
    aarch64-linux = {
      artifact = "driveway-0.1.1-aarch64-unknown-linux-gnu.tar.gz";
      hash = "sha256-PM7Scz9Nh8ndm8EBMOkaZUAq2rnfDfxNnR9GYEYwAIg=";
    };
  };
}
