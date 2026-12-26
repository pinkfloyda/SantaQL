class Santaql < Formula
  desc "Read-only query language for tables and nested data"
  homepage "https://github.com/pinkfloyda/SantaQL"
  url "https://github.com/pinkfloyda/SantaQL/releases/download/v0.0.1/santaql-0.0.1-macos-arm64.tar.gz"
  version "0.0.1"
  sha256 "e8a79fe29e32487581f67d16c6256b003c9e8e82262c8d8e12d5fdecb78d5285"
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
