# Dateshelf

Dateshelf är ett Windows-program i Rust för att samla bilder från en hårddisk. Filnamnen behålls och bildfilerna skrivs inte om. ZIP-filen innehåller en körfil för 64-bitars Windows samt Rust-källkoden.

## Döp om bilder (0.11.0)

Växla till **Döp om** högst upp i fönstret och öppna **Namnmall…**. Namnet byggs av klossar i vald ordning: Beställare, Projekt, Jobb och Datum, följt av ett löpnummer, till exempel `GHP-Brollop-261206-001.raw` eller `Privat-261206-001.raw`.

- **Tomma klossar hoppas över** utan dubbla skiljetecken.
- **Datumformat** byggs av `YYYY`, `YY`, `MM`, `MMMM` (månadsnamn) och `DD`.
- **Löpnumret** räknas per mapp och prefix (alltså per dag) i ordning efter ändringsdatum och sökväg. Antalet siffror väljer du själv och det ökas automatiskt när det inte räcker.
- **Befintliga namn skrivs aldrig över.** Nummer som redan finns i mappen hoppas över, så ett nytt körning ger inga byten fram och tillbaka.
- **XMP-filer** följer med och får samma nya namn som bilden.
- **Beställare i originalnamnet:** står ett känt namn (Privat, samt de du använt förut) i det gamla filnamnet används det i stället för fältet.
- **Av** för "Flytta också till datummappar" döps bilderna om där de ligger. På sorteras de till målmappen och får de nya namnen.
- Beställare, projekt och jobb du använt sparas och visas som snabbval, och hela mallar kan sparas under eget namn.

## Installation och uppdatering

Hämta `Dateshelf_x.y.z_x64-setup.exe` från sidan Releases på GitHub och kör den. Installationen kan hämta ExifTool åt dig. Programmet söker själv efter nya versioner vid start och under Inställningar. Nya releaser byggs genom att pusha en tagg som `v0.10.2`.

## Gränssnitt (0.9.0)

Fönstret är byggt i tre steg: **Välj mappar**, **Granska**, **Sortera**. En enda huvudknapp byter roll efter steg.
Efter förhandsvisningen visas sammanfattningsrutor (bilder som flyttas, dubbletter, skärmdumpar, mappar som tas bort) som går att klicka på för att filtrera tabellen, samt en sökruta.
Ovanliga val ligger under **Avancerat** (ExifTool, biblioteksoriginal, städning). Du kan släppa en mapp på källa- eller målfältet. Efter sortering finns **Öppna målmappen**.

## Sortera bilder

1. Packa upp ZIP-filen i Utforskaren och dubbelklicka på `dateshelf.exe`.
2. Klicka på **Välj källa…** och välj din hårddisk eller en mapp. Klicka på **Välj mål…** eller skriv sökvägen till en ny målmapp. En målmapp under källan utesluts från sökningen.
3. Klicka på **Förhandsvisa**. Sorteringsrapporten visar föreslagna flyttar, kopior och mappar som kan tas bort. Använd **Spara rapport…** för att spara hela rapporten som en textfil.
4. Klicka på **Sortera bilder** när du har granskat rapporten och bekräfta i dialogrutan. Sorteringen genomför förhandsvisningens plan utan att granska bilderna igen: samma mål, datum och dubblettbedömning. Före varje flytt kontrolleras att filen har samma storlek och ändringstid som vid förhandsvisningen, och kopior verifieras mot källans innehåll medan de skrivs (BLAKE3). Bilder och XMP-filer som tillkommit, ändrats eller tagits bort efteråt ligger kvar och listas som `INTE I FÖRHANDSVISNINGEN`. Förhandsvisa igen för att ta med dem.

Klicka på **Avbryt** för att stoppa en körning. Om en bild håller på att flyttas slutför programmet den tillsammans med eventuella XMP-filer och stannar innan nästa bild. Det kan ta en stund för stora filer. Redan genomförda flyttar ligger kvar och återstående filer finns kvar i källan. Vid avbrott under bildflytten startar ingen mappstädning. Om städningen redan har börjat stannar den efter aktuell mapp. Klicka på **Förhandsvisa** igen för att fortsätta med de bilder som finns kvar.

Programmet läser EXIF-datum och vanliga bildformat direkt (för raw-filer bara filens första megabyte, och för Fujifilm RAF den inbäddade JPEG-bilden) och frågar bara ExifTool om bilder där inget datum hittades. Flera ExifTool-processer körs då parallellt. ExifTool är valfritt och ger metadata för fler format. Det hittas automatiskt om det finns i Windows sökväg för program, eller så kan du välja körfilen med **Välj .exe…**. [ExifTool](https://exiftool.org/)

Du kan ange en iPhoto- eller Bilder-biblioteksmapp som källa, eller låta programmet hitta den i ett större mappträd. Programmet kopierar biblioteksoriginal som standard. Kryssa i **Flytta även biblioteksoriginal** om du vill flytta originalen från en **kopia av biblioteket**. Flytten kan göra att biblioteket inte längre kan öppna sina bilder. [Apples anvisningar för export av original](https://support.apple.com/en-us/108306)

Senaste källa, målmapp, ExifTool-sökväg och kryssrutor sparas per Windows-användare när du startar en förhandsvisning eller stänger fönstret.

Under sökningen visas hur många bildfiler programmet har hittat hittills. När antal och sorteringsplan är kända visar förloppsindikatorn hur många bilder som granskats eller behandlats. Under sorteringen visas genomförda bilder, återstående bilder, fel och en uppskattad tid som beräknas från den uppmätta takten. Tiden gäller bildsorteringen och kan ändras när stora filer behandlas. XMP-filer räknas tillsammans med sina bilder.

## Mappstädning

**Städa källmappar och arkivera XMP, Mac-rester och miniatyrer** är på som standard. Städningen går från undermapparna uppåt och tar bort tomma mappar eller mappar som bara innehåller `.DS_Store`, `.localized`, `Thumbs.db`, `ehthumbs.db`, `ehthumbs_vista.db` eller `desktop.ini`. Skrivskyddade filer med de namnen kan också tas bort. Mappar som bara innehåller tomma mappar tas bort nivå för nivå. Själva källmappen du valde tas också bort när den blivit tom, men aldrig en hårddiskrot eller en mapp som innehåller målmappen. Målmappen, fotobibliotek och kända programpaket skyddas.

Verifierade AppleDouble-filer (`._*`) samt filer under `__MACOSX`, `.AppleDouble`, `.Spotlight-V100` och `.fseventsd` arkiveras i `Mac-rester` med sin relativa mappstruktur. Därefter städas tomma källmappar. Papperskorgar som `.Trashes` och `.Trash-1000`, andra punktfiler, Picasa-inställningar, Lightroom-kataloger och andra databaser bevaras. En mapp utanför den valda källan ligger också kvar.

PNG-filer i `.Thumbnail` med en långsida på högst 512 pixlar arkiveras i `Miniatyrer`, även om de saknar filändelse. `THM`-filer ligger kvar med sina videor. Rawstudios dolda `.rawstudio`-mappar med redigeringsdata skyddas.

Städningen bedömer varje mapps innehåll för sig. Om en flytt misslyckas kan andra tomma mappar fortfarande tas bort. Rapporten visar mappar som kan tas bort och varför andra mappar blev kvar, inklusive låsta filer och läsfel.

## XMP-filer

En XMP-fil bredvid en bild följer med vid flytt eller kopiering. `IMG_4128.xmp` matchas mot bildens grundnamn. `IMG_4128.CR3.xmp` matchas mot hela bildfilens namn. Om en RAW-fil och en JPEG delar grundnamn kopplas den gemensamma XMP-filen till RAW-filen. Vid flera möjliga RAW-filer eller andra oklara matchningar ligger XMP-filen kvar. Om en bild får suffix för att undvika en krock får den medföljande XMP-filen samma suffix.

Vid mappstädning flyttas en XMP-fil utan möjlig matchning i samma mapp till `Fristående XMP` i målmappen. Dess relativa mappstruktur följer med. Förhandsvisningen visar exakt vart filen ska flyttas.

## Sorteringsregler

| Filer | Mål och kriterier |
|---|---|
| Övriga bilder | `YYYY/YYYY-MM/YYYY-MM-DD`. Datum från bildmetadata har företräde. Därefter provas datum i filnamn som `Privat-070622-002.jpg` eller `Studio-BO-080731-413.jpg`. Sist används filens ändringsdatum eller `Okänt datum`. |
| Exakta dubbletter | `YYYY/Dubbletter`, med datum enligt samma regler. Programmet jämför bara bilder med samma filstorlek och jämför då innehållet byte för byte, så att inte alla bilder behöver läsas i sin helhet vid förhandsvisningen. En redan sorterad fil, eller den första träffen i den sorterade genomgången av källan, blir referens. Dubbletter har företräde framför meme- och screenshotreglerna. |
| Misstänkta screenshots | Samlas direkt i `Misstänkta screenshots`. Ett filnamn som innehåller exempelvis `screenshot`, `screen capture`, `skärmdump` eller `skärmavbild` räcker, liksom uttrycklig metadata om skärmdump. En PNG, BMP eller WebP utan kamerametadata hamnar också här om kortsidan är minst 700 px och proportionen ligger nära 16:9, 16:10 eller 19,5:9–20:9. |
| Misstänkta memes | Samlas direkt i `Misstänkta memes`. Programmet letar efter ord som `meme`, `memes`, `dank` och frasen `reaction image` i namnet. En nästan kvadratisk GIF eller WebP utan kamerametadata räknas också som en kandidat om kortsidan är 320–768 px och långsidan är högst 20 procent längre. |

Filnamnsregeln känner igen `namn-ÅÅMMDD-löpnummer` och `namn-ÅÅÅÅMMDD-löpnummer`. Löpnumret ska ha tre till sex siffror. Tvåsiffriga år tolkas inom 1970–2069. Sorteringsrapporten anger om datumet kom från bildmetadata, filnamn eller ändringsdatum.

Vid namnkrock får filen suffixet `_1`, `_2` och så vidare före filändelsen. Den befintliga filen ligger kvar. Klassningen av memes och screenshots behöver mänsklig granskning. En grafikfil kan flaggas och en omdöpt skärmdump kan missas.

Sökningen omfattar undermappar, bildformat som JPEG, PNG, GIF, TIFF, WebP, HEIC, AVIF och kamerafiler som DNG, CR2, CR3, NEF, ARW och RAF. Bland grafik- och redigeringsformaten ingår även Photoshop `PSD`, `PSB`, `PSDT`, Illustrator `AI`, `EPS`, `SVG`, JPEG 2000, JFIF, JPEG XR, PICT och XCF. Symboliska länkar och Windows-kataloglänkar hoppas över.

I igenkända iPhoto- och Bilder-paket söker programmet i `Masters` eller `Originals`. Förhandsvisningar, redigeringar, album, biblioteksdatabasen och videor ingår inte. Bilder som bara finns i iCloud behöver laddas ner först. För ett bibliotek med en annan intern struktur kan du exportera originalen till en vanlig mapp och sortera den.

Vid en ny körning jämförs källbilderna med befintliga bilder i målet. I kopieringsläget hoppas biblioteksbilder över om samma innehåll redan finns där. På samma volym flyttar programmet filen utan att skriva om den, med en hårdlänk eller, på exFAT och FAT som saknar hårdlänkar, med ett namnbyte. Om en grupp misslyckas flyttas namnbytta filer tillbaka. När en flytt kräver kopiering skriver programmet först till en temporär fil, verifierar innehållet och publicerar kopian utan överskrivning. Källan tas sedan bort. En bild och dess XMP-filer hanteras som en grupp: om en fil i gruppen misslyckas tas de redan skrivna kopiorna bort från målet och hela gruppen ligger kvar i källan. Om ett fel avbryter körningen kan redan avslutade flyttar ligga kvar. Läsfel och misslyckade flyttar ger en felkod.

## Bygg från källkod

Från version 0.4 är fönstret byggt med Tauri: ett webbgränssnitt i `ui/` och Rust-koden i `src/`. Samma `dateshelf.exe` öppnar fönstret när den startas utan argument och fungerar som sorteringsprogram på kommandoraden när den får argument. Språket väljs uppe till höger (svenska eller engelska). Fler språk läggs till i `ui/i18n.js`. Själva sorteringsrapporten är fortfarande på svenska.

Med Rust 1.89 eller senare:

```text
cargo build --locked --release
cargo test --locked
```

- **Windows:** WebView2 behövs; det finns i Windows 10 och 11.
- **macOS:** Xcode Command Line Tools.
- **Linux:** `libwebkit2gtk-4.1-dev`, `libgtk-3-dev` och `librsvg2-dev` (Debian/Ubuntu-namn).

Inställningarna sparas i `%LOCALAPPDATA%\Bildsorteraren` (programmets tidigare namn, mappen behålls så att inställningar följer med) på Windows, `~/Library/Application Support/Bildsorteraren` på macOS och `~/.config/bildsorteraren` på Linux. Befintliga Windows-inställningar från 0.3 läses in som de är.

Windows-versionen har testats med skapade bildfiler och ett simulerat iPhoto-paket. macOS- och Linux-byggena är förberedda men ännu inte provkörda.

## Plan för en senare namnbytesfunktion

1. Lägg till ett val för namnbyte i fönstret med samma förhandsvisning och bekräftelse som sorteringen. Börja med den redan sorterade katalogen. Visa före och efter per fil, exempelvis `IMG_4128.CR3 → 2021-08-03_0001.CR3`.
2. Erbjud namnmallar med datum, ursprungsnamn och löpnummer, exempelvis `{date}_{seq:04}`. Beräkna numren i stabil ordning efter fotodatum och sökväg. Bevara filändelserna och ge RAW, JPEG och en matchande XMP-sidofil samma stam när de hör ihop.
3. Validera hela planen innan något skrivs. Kontrollera reserverade namn, längd, skillnader i versaler och krockar utanför urvalet. Använd temporära namn vid byten som `A → B` och `B → A`.
4. Spara ursprungsnamn, målnamn och utfallet av varje namnbyte i en journal som kan användas för att slutföra eller ångra ett avbrutet jobb. Testa krockar, namnbyten som bara ändrar skiftläge, filer utan fotodatum, grupperade sidofiler och avbrott mellan de två stegen.
