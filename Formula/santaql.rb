class Santaql < Formula
  desc "Read-only query language for tables and nested data"
  homepage "https://github.com/pinkfloyda/SantaQL"
  url "https://github.com/pinkfloyda/SantaQL/releases/download/v0.0.8/santaql-0.0.8-macos-arm64.tar.gz"
  version "0.0.8"
  version_scheme 1
  sha256 "3e90eba94bf53d62611523cac7b5ff475207c32a6a41cb87e717c0a1eec34b6e"
  license "MIT"

  depends_on arch: :arm64
  depends_on :macos

  def install
    bin.install "santaql"
  end

  test do
    assert_equal "santaql #{version}", shell_output("#{bin}/santaql --version").strip
    (testpath/"Booking.csv").write "id,nights\nB1,2\nB2,3\n"
    assert_match '"nights": 5', shell_output("#{bin}/santaql . -q 'Booking | stats { nights: sum(nights) }'")
  end
end
