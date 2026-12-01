require ["comparator-i;ascii-numeric", "date", "relational", "spamtest", "spamtestplus", "vacation", "variables"];
set "d" "$";
set "rule" "1 vacation 1";
if false {
if currentdate :value "ge" "iso8601" "2030-01-02T09:00:00Z" {
if currentdate :value "le" "iso8601" "2030-01-09T17:30:00Z" {
if not spamtest :percent :value "ge" :comparator "i;ascii-numeric" "50" {
vacation :mime :subject "Away" "Content-Type: text/plain; charset=\"utf-8\"
Content-Transfer-Encoding: base64

SSBhbSBhd2F5Lg==
";
}
}
}
}
