class Santaql < Formula
  desc "Read-only query language for tables and nested data"
  homepage "https://github.com/pinkfloyda/SantaQL"
  url "https://github.com/pinkfloyda/SantaQL/releases/download/v0.0.11/santaql-0.0.11-macos-arm64.tar.gz"
  version "0.0.11"
  version_scheme 1
  sha256 "1d31945c6cb0e2c9a426ffc4e161093af1388a312f444ddd6e5e62b1d6e73574"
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
