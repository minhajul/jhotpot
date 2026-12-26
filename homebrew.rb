# Made by the releases of github.com/minhajul/jhotpot, from its homebrew.rb. Change it there.
class Jhotpot < Formula
  desc "Menu bar app for screenshots, including entire scrolling pages"
  homepage "https://jhotpot-app.vercel.app"
  url "https://github.com/minhajul/jhotpot/releases/download/vVERSION/Jhotpot.tar.gz"
  sha256 "CHECKSUM"
  license "MIT"

  depends_on arch: :arm64
  depends_on macos: :sonoma

  def install
    # Homebrew has taken the contents out of the app, so put them back.
    (prefix/"Jhotpot.app").install "Contents"
    (bin/"jhotpot").write <<~SH
      #!/bin/bash
      exec /usr/bin/open "#{opt_prefix}/Jhotpot.app"
    SH
  end

  def caveats
    <<~EOS
      Open Jhotpot with:
        jhotpot
      Then look for two overlapping squares in the menu bar; there is no Dock icon.

      Jhotpot is not notarized by Apple. Its source code is at
        https://github.com/minhajul/jhotpot
    EOS
  end

  test do
    system "/usr/bin/codesign", "--verify", "--strict", prefix/"Jhotpot.app"
  end
end
