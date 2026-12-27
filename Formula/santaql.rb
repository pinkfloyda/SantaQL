class Santaql < Formula
  desc "Read-only query language for tables and nested data"
  homepage "https://github.com/pinkfloyda/SantaQL"
  url "https://github.com/pinkfloyda/SantaQL/releases/download/v0.0.2/santaql-0.0.2-macos-arm64.tar.gz"
  version "0.0.2"
  sha256 "f22f8e14aeacdcde923ac66488f0f6144308be62712c83dd148dd5fe95da66fa"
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
