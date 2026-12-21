# Homebrew formula template for Muster.
#
# `cargo xtask formula` (run by .github/workflows/release.yml) fills in the version and the two
# SHA-256 checksums and writes muster.rb, which the release workflow copies to the root of the
# igmrrf/homebrew-taps tap repository. Install with:
#
#   brew install igmrrf/taps/muster
#
# Only the `muster` binary is installed (plus its man pages and completions). `mr` is an
# optional alias you add with `muster completions <shell> --install`; it never clashes with
# the `myrepos` formula.
class Muster < Formula
  # Repository that hosts the release tarballs (rename here only).
  GITHUB_REPO = "igmrrf/muster".freeze

  desc "Terminal-first personal command centre for tasks, calendar and feeds"
  homepage "https://github.com/#{GITHUB_REPO}"
  version "{{VERSION}}"
  license any_of: ["MIT", "Apache-2.0"]

  on_macos do
    on_arm do
      url "https://github.com/#{GITHUB_REPO}/releases/download/v{{VERSION}}/muster-{{VERSION}}-aarch64-apple-darwin.tar.gz"
      sha256 "{{SHA256_AARCH64}}"
    end
    on_intel do
      url "https://github.com/#{GITHUB_REPO}/releases/download/v{{VERSION}}/muster-{{VERSION}}-x86_64-apple-darwin.tar.gz"
      sha256 "{{SHA256_X86_64}}"
    end
  end

  depends_on :macos

  def install
    bin.install "bin/muster"
    man1.install "share/man/man1/muster.1"
    man5.install "share/man/man5/muster-keys.5"
    zsh_completion.install "share/zsh/site-functions/_muster"
    bash_completion.install "share/bash-completion/completions/muster"
    fish_completion.install "share/fish/vendor_completions.d/muster.fish"
  end

  def caveats
    <<~EOS
      Only `muster` is installed. To add the optional `mr` alias and shell completions
      (skipped when `mr` is already taken, e.g. by myrepos), run:
        muster completions zsh --install    # or bash / fish
    EOS
  end

  test do
    assert_match "muster #{version}", shell_output("#{bin}/muster --version")
    assert_match "muster", shell_output("#{bin}/muster completions zsh")
  end
end
