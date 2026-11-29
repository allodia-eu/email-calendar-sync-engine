require ["date","relational","vacation"];
# rule:[Out-of-Office]
if allof (currentdate :zone "+0000" :value "ge" "iso8601" "2030-01-02T09:00:00Z", currentdate :zone "+0000" :value "le" "iso8601" "2030-01-09T17:30:00Z")
{
	vacation :days 7 :subject "Away" :from "carol@example.com" :mime text:
Content-Type: multipart/alternative; boundary="=_alternative"

--=_alternative
Content-Type: text/plain; charset=utf-8
Content-Transfer-Encoding: quoted-printable

I am away.
Back on the ninth.
--=_alternative
Content-Type: text/html; charset=utf-8
Content-Transfer-Encoding: quoted-printable

<p>I am away.</p>
<p>Back on the <b>ninth</b>. Caf=C3=A9</p>
--=_alternative--
.
;
}
