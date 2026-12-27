# Pre-built GitHub Release metadata consumed by flake.nix (`drivevfs-bin`).
# After pushing a tagged release (e.g. v0.1.0), update this file with:
#   ./scripts/update-release-nix.sh <owner/repo> v0.1.0
{
  version = "0.1.0";
  repo = "OWNER/drivevfs";
  assets = {
    x86_64-linux = {
      artifact = "drivevfs-0.1.0-x86_64-unknown-linux-gnu.tar.gz";
      hash = "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
    };
    aarch64-linux = {
      artifact = "drivevfs-0.1.0-aarch64-unknown-linux-gnu.tar.gz";
      hash = "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
    };
  };
}
