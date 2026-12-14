class Thermocap < Formula
  desc "Apple Silicon macOS thermal cap CLI with direct AppleSMC FFI"
  homepage "https://github.com/narm-dev/thermocap"
  version "0.1.0"
  license "MIT"

  depends_on :macos
  depends_on arch: :arm64

  url "https://github.com/narm-dev/thermocap/releases/download/v#{version}/thcap-v#{version}-aarch64-apple-darwin.tar.gz"
  sha256 "REPLACE_WITH_SHA256_FROM_RELEASE"

  def install
    bin.install "thcap"
  end

  def caveats
    <<~EOS
      To enable passwordless AppleSMC fan control, install the privileged helper:
        sudo thcap setup
        thcap doctor

      To remove the privileged helper and sudoers entry later:
        sudo thcap uninstall
    EOS
  end

  test do
    assert_match "thermocap #{version}", shell_output("#{bin}/thcap version")
  end
end
