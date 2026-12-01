require ["comparator-i;ascii-numeric", "relational", "spamtest", "spamtestplus", "vacation", "variables"];
set "d" "$";
set "rule" "1 vacation 1";
if false {
if not spamtest :percent :value "ge" :comparator "i;ascii-numeric" "50" {
vacation :mime :subject "Away" "Content-Type: text/plain; charset=\"utf-8\"
Content-Transfer-Encoding: base64

SSBhbSBhd2F5Lg==
";
}
}
