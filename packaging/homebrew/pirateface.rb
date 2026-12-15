# Homebrew formula template. The release workflow fills the @@...@@ tokens from the published
# release's SHA256SUMS and pushes the result to whit3rabbit/homebrew-tap as Formula/pirateface.rb.
# Install: brew install whit3rabbit/tap/pirateface
class Pirateface < Formula
  desc "Unofficial Rust port of the Pirate Face CLI: Hugging Face models over BitTorrent"
  homepage "https://github.com/whit3rabbit/pirateface-rs"
  version "@@VERSION@@"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/whit3rabbit/pirateface-rs/releases/download/v#{version}/pirateface-#{version}-aarch64-apple-darwin.tar.gz"
      sha256 "@@SHA_MACOS_ARM@@"
    end
    on_intel do
      url "https://github.com/whit3rabbit/pirateface-rs/releases/download/v#{version}/pirateface-#{version}-x86_64-apple-darwin.tar.gz"
      sha256 "@@SHA_MACOS_INTEL@@"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/whit3rabbit/pirateface-rs/releases/download/v#{version}/pirateface-#{version}-aarch64-unknown-linux-musl.tar.gz"
      sha256 "@@SHA_LINUX_ARM@@"
    end
    on_intel do
      url "https://github.com/whit3rabbit/pirateface-rs/releases/download/v#{version}/pirateface-#{version}-x86_64-unknown-linux-musl.tar.gz"
      sha256 "@@SHA_LINUX_INTEL@@"
    end
  end

  def install
    bin.install "pf", "pirateface"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/pf --version")
  end
end
