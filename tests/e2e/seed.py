import imaplib,ssl,sys,time,datetime,email.utils
from email.message import EmailMessage
c=ssl.create_default_context(cafile=sys.argv[1]+"/pki/ca.pem")
c.verify_flags&=~ssl.VERIFY_X509_STRICT
m=imaplib.IMAP4_SSL("localhost",1993,ssl_context=c);m.login(sys.argv[2],"geheim")
now=time.time()
def add(sub,frm,days,text=None,html=None,mid=None,refs=None,att=None,flags=""):
    e=EmailMessage();e["From"]=frm;e["To"]="Eva Müller <eva@example.org>, Tom <tom@example.org>";e["Subject"]=sub
    t=now-days*86400;e["Date"]=email.utils.formatdate(t,localtime=True);e["Message-ID"]=mid or email.utils.make_msgid(domain="example.org")
    if refs:e["References"]=" ".join(refs);e["In-Reply-To"]=refs[-1]
    e.set_content(text or "x")
    if html:e.add_alternative(html,subtype="html")
    if att:e.add_attachment(b"\1\2\3"*att,maintype="application",subtype="octet-stream",filename="berge.bin")
    print(m.append("INBOX",flags,imaplib.Time2Internaldate(t),e.as_bytes())[0],end=" ")
add("Alt","Opa <opa@example.org>",60,"Sehr alte Nachricht")
add("Wanderung am Wochenende","Max Groß <max@example.org>",3,"Hallo Eva,\n\nwollen wir am Samstag wandern? Route: https://example.org/route?id=5\n\nViele Grüße\nMax",mid="<w1@example.org>",flags="\\Seen")
add("Re: Wanderung am Wochenende","Tom <tom@example.org>",2,"Ich nehme den Rucksack mit.\n\nAm Donnerstag schrieb Max:\n> wollen wir am Samstag wandern?",mid="<w3@example.org>",refs=["<w1@example.org>","<w2@example.org>"],flags="\\Seen")
add("Re: Wanderung am Wochenende","Max Groß <max@example.org>",1,"Super, Treffpunkt 9 Uhr am Bahnhof.",mid="<w2@example.org>",refs=["<w1@example.org>"])
add("Newsletter Dezember","Gärtnerei Grün <news@gruen.example>",.2,"Text",html='<html><head><style>.p{display:none}</style></head><body><div class="p">Vorschau</div><table width=600><tr><td><h1>Winterangebote</h1><p>Jetzt <b>20 % Rabatt</b> auf alle <i>Zimmerpflanzen</i>.</p><img src="https://t.example/x.gif"><ul><li>Monstera</li><li>Ficus</li></ul><a href="https://gruen.example/shop?a=1&amp;b=2">Zum Shop</a></td></tr></table><hr><p>Gärtnerei Grün GmbH</p></body></html>')
add("Fotos","Lena Vogt <lena@example.org>",.1,"Die Bilder im Anhang!",att=400000)
add("Rechnung","Stadtwerke <service@stadtwerke.example>",5,"Ihre Rechnung ist da.")
