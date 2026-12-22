#!/usr/bin/env python3
"""Build the 4 Polish Scrabble flashcard decks from PFS OSPS + SJP:
  * data/pl_scrabble_2.tsv  (129 official OSPS 2-letter words)
  * data/pl_scrabble_3.tsv  (1519 official OSPS 3-letter words, frequency-ranked)
  * data/pl_scrabble_7.tsv  (1000 top 7-letter bingos, frequency-ranked)
  * data/pl_scrabble_z.tsv  (1000 words with Ź, 3-7 letters, length + frequency ranked)
"""

import csv
import html
import json
import math
import os
import re
import sys
import zipfile
from collections import Counter, defaultdict

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
CACHE = os.path.join(HERE, ".cache")
DATA = os.path.join(ROOT, "data")

ALPHABET = "aąbcćdeęfghijklłmnńoópqrsśtuvwxyzźż"
LETTER_PTS = {
    "a": 1, "e": 1, "i": 1, "n": 1, "o": 1, "r": 1, "s": 1, "w": 1, "z": 1,
    "c": 2, "d": 2, "k": 2, "l": 2, "m": 2, "p": 2, "t": 2, "y": 2,
    "b": 3, "g": 3, "h": 3, "j": 3, "ł": 3, "u": 3,
    "ą": 5, "ę": 5, "f": 5, "ó": 5, "ś": 5, "ż": 5,
    "ć": 6, "ń": 7, "ź": 9,
}
# Official Polish Scrabble (PFS) 98-letter tile distribution (+ 2 blanks = 100).
LETTER_COUNT = {
    "a": 9, "i": 8, "e": 7, "o": 6, "n": 5, "z": 5, "r": 4, "s": 4, "w": 4,
    "y": 4, "c": 3, "d": 3, "k": 3, "l": 3, "m": 3, "p": 3, "t": 3,
    "b": 2, "g": 2, "h": 2, "j": 2, "ł": 2, "u": 2,
    "ą": 1, "ę": 1, "f": 1, "ó": 1, "ś": 1, "ż": 1,
    "ć": 1, "ń": 1, "ź": 1,
}


def rack_probability_ways(rack: str) -> int:
    """Number of ways to draw `rack` from the 98 Polish letter tiles (0 if impossible without blanks)."""
    ways = 1
    for ch, cnt in Counter(rack.lower()).items():
        avail = LETTER_COUNT.get(ch, 0)
        if cnt > avail:
            return 0
        ways *= math.comb(avail, cnt)
    return ways

FALLBACK_LEMMA_GLOSS = {
    "błądzić": "chodzić bez celu, mylić drogę; popełniać błędy",
    "bździu": "od bździoch / bździć (pot., wulg.)",
    "dogryźć": "gryząc, zjeść do końca; dokuczyć komuś słowami",
    "dokonać": "zrobić coś ważnego, doprowadzić do skutku",
    "dopędzić": "biegnąc lub jadąc, dogonić kogoś",
    "dosadzić": "posadzić dodatkowo rośliny; pot. ostro komuś odpowiedzieć",
    "dostawać": "otrzymywać coś; sięgać do czegoś",
    "dotknąć": "tknąć, musnąć ręką; poruszyć lub urazić kogoś",
    "dotyczyć": "odnosić się do kogoś lub czegoś, mieć związek",
    "dotykać": "stykać się z czymś, przykładać rękę; poruszać temat",
    "dowiedzieć": "uzyskać wiadomość, informację o czymś",
    "dowodzić": "kierować oddziałem, grupą; wykazywać prawdziwość czegoś",
    "dowozić": "przywozić na miejsce, dostarczać pojazdem",
    "działać": "funkcjonować, być czynnym; wywierać wpływ",
    "dzisiaj": "w bieżącym dniu; w obecnych czasach, dziś",
    "dzwonić": "wydawać dźwięk dzwonka; telefonować do kogoś",
    "dźwigać": "podnosić lub nieść z trudem coś ciężkiego",
    "gawędzić": "prowadzić swobodną, przyjacielską rozmowę",
    "granica": "linia oddzielająca terytoria; kres, miara",
    "gwoździć": "przybijać gwoździami",
    "komisja": "zespół osób powołany do określonych zadań",
    "konkurs": "zawody lub postępowanie wyłaniające najlepszych",
    "koszula": "część ubrania okrywająca tułów i ręce",
    "martwić": "wprawiać w smutek, niepokoić (się)",
    "maszyna": "urządzenie mechaniczne wykonujące pracę",
    "mieszać": "łączyć składniki ruchem; wprowadzać zamęt",
    "nacedzić": "cedząc, napełnić lub przygotować pewną ilość płynu",
    "nagrozić": "wypowiedzieć wiele gróźb pod czyimś adresem",
    "nagryźć": "nadgryźć, naruszyć zębami powierzchnię czegoś",
    "nakadzić": "wypełnić pomieszczenie dymem kadzidła",
    "naprzód": "w kierunku przed siebie; najpierw, wpierw",
    "napędzić": "zagonić w jedno miejsce; przysporzyć (np. strachu)",
    "naradzić": "odbyć naradę, wspólnie coś obmyślić",
    "nauczyć": "przekazać wiedzę lub umiejętność",
    "nawłazić": "pot. wejść w dużej liczbie w jakieś miejsce",
    "nazwozić": "zwożąc, zgromadzić czegoś dużo w jednym miejscu",
    "nazywać": "nadawać imię, nazwę; określać jakimś mianem",
    "obgryźć": "ogryźć ze wszystkich stron (np. kość, paznokcie)",
    "objechać": "jadąc, okrążyć coś lub odwiedzić wiele miejsc",
    "obmrozić": "spowodować lekkie odmrożenie lub oszronienie",
    "obradzić": "wydać obfity plon (o roślinach)",
    "obsadzić": "posadzić rośliny wokół; powierzyć stanowiska lub role",
    "obudzić": "przerwać czyjś sen; wywołać uczucie, wspomnienie",
    "obwodzić": "otaczać linią, obramowaniem; wodzić wzrokiem",
    "obłazić": "pot. chodzić po czymś; tracić sierść lub farbę",
    "ochrona": "zabezpieczenie przed szkodą; służba pilnująca bezpieczeństwa",
    "oczadzić": "zatruć czadem (tlenkiem węgla); zadymić",
    "odbierać": "brać z powrotem lub przyjmować coś przesłanego",
    "odchodzić": "oddalać się skądś; porzucać pracę lub stanowisko",
    "odebrać": "wziąć coś przysługującego lub zabrać komuś",
    "odjechać": "oddalić się pojazdem; pot. stracić poczucie realiów",
    "odpędzić": "zmusić do odejścia, odgonić",
    "odradzić": "zniechęcić kogoś do jakiegoś zamiaru",
    "odrodzić": "przywrócić do życia, odnowić duchowo lub biologicznie",
    "odsadzić": "odsunąć, oddzielić; zdystansować rywali w biegu",
    "odwołać": "anulować zapowiedziane wydarzenie; zdjąć ze stanowiska",
    "oglądać": "patrzeć uważnie na coś, zwiedzać lub śledzić widowisko",
    "ogrodzić": "otoczyć płotem, murem, siatką",
    "ogładzić": "uczynić gładkim; nadać komuś dobre maniery",
    "okazywać": "ujawniać uczucie lub cechę; przedstawiać dokument",
    "okolica": "obszar otaczający jakieś miejsce, sąsiedztwo",
    "opowiedzieć": "przedstawić słowami przebieg zdarzeń",
    "opuścić": "wyjechać skądś, zostawić; przesunąć w dół",
    "opóźnić": "spowodować, że coś następuje później niż planowano",
    "osadzić": "umocować w czymś; umieścić (np. w więzieniu, w roli)",
    "oszaleć": "stracić zmysły; wpaść w skrajny zachwyt lub gniew",
    "oszukać": "wprowadzić w błąd dla korzyści, okłamać",
    "osądzić": "wydać wyrok lub opinię o kimś",
    "osłodzić": "dodać cukru; uczynić coś milszym, złagodzić przykrość",
    "otwierać": "uchylać drzwi, okno, wieko; rozpoczynać działalność",
    "oznaczać": "być znakiem czegoś, znaczyć; opatrywać znakiem",
    "pewność": "brak wątpliwości, przekonanie o prawdziwości czegoś",
    "planować": "układać plan działania, zamierzać coś zrobić",
    "pobliże": "bliskie sąsiedztwo, nieduża odległość",
    "pobyć": "spędzić pewien czas w jakimś miejscu",
    "podejście": "sposób traktowania sprawy; wznoszący się odcinek drogi",
    "podejść": "zbliżyć się pieszo; podstępnie kogoś oszukać",
    "podleźć": "pot. podejść powoli lub z trudem; podpełznąć",
    "podnieść": "unieść w górę; zwiększyć wartość lub natężenie",
    "podobać": "wzbudzać aprobatę, przypadać do gustu (podobać się)",
    "podłazić": "pot. zbliżać się powoli, podchodzić",
    "podłoga": "pozioma powierzchnia wykańczająca spód pomieszczenia",
    "pogodzić": "doprowadzić do zgody; połączyć sprzeczne sprawy",
    "pogrozić": "zwrócić się do kogoś z groźbą, ostrzeżeniem",
    "pokonać": "zwyciężyć przeciwnika; przebyć przeszkodę lub dystans",
    "pomagać": "udzielać pomocy, wspierać kogoś w działaniu",
    "pomrozić": "uszkodzić mrozem wiele roślin; zamrozić",
    "pomyłka": "błąd, nieporozumienie, niewłaściwy wybór",
    "pomyśleć": "skierować myśli ku czemuś, rozważyć",
    "pomówić": "bezpodstawnie zarzucić komuś czyn; porozmawiać",
    "poniżej": "niżej niż coś; mniej niż podana wartość",
    "ponudzić": "nudzić przez pewien czas (się)",
    "popędzić": "pobiec bardzo szybko; ponaglić do ruchu",
    "porazić": "uszkodzić prądem lub chorobą; silnie wstrząsnąć",
    "porodzić": "przestarz. wydać na świat potomstwo, urodzić",
    "posadzić": "pomóc usiąść; umieścić roślinę w ziemi",
    "posądzić": "podejrzewać kogoś o zły czyn, przypisać winę",
    "powiedzieć": "wyrazić myśl słowami, oznajmić",
    "powieźć": "zawieźć pojazdem; potoczyć spojrzeniem",
    "powozić": "kierować zaprzęgiem konnym",
    "powłazić": "pot. wejść kolejno lub w dużej liczbie",
    "pozwalać": "dawać przyzwolenie, nie zabraniać",
    "pozwolić": "udzielić zgody, umożliwić coś",
    "pozwozić": "zwożąc z różnych miejsc, zgromadzić w jednym",
    "pozycja": "położenie, postawa ciała; stanowisko lub dzieło",
    "pozłazić": "pot. zejść z góry (o wielu osobach); złuszczyć się",
    "połazić": "pot. pochodzić przez pewien czas bez celu",
    "położyć": "umieścić w pozycji leżącej; ułożyć na czymś",
    "program": "plan działań; audycja lub aplikacja komputerowa",
    "przeciw": "wbrew komuś lub czemuś, naprzeciw",
    "przejąć": "wziąć we władanie od kogoś; głęboko poruszyć",
    "przejścia": "trudne doświadczenia życiowe; zob. przejście",
    "przejście": "miejsce do przechodzenia; zmiana stanu",
    "przejść": "przebyć drogę pieszo; zmienić stan lub właściciela",
    "przeżycie": "silne doświadczenie emocjonalne; utrzymanie się przy życiu",
    "przeżyć": "pozostać przy życiu; doświadczyć czegoś głęboko",
    "przybyć": "dotrzeć na miejsce; zwiększyć się liczebnie",
    "przyjść": "dotrzeć dokądś pieszo; nastąpić (o porze, stanie)",
    "ratować": "udzielać pomocy w niebezpieczeństwie, ocalać",
    "rozleźć": "pot. rozejść się w różne strony; rozpaść się ze starości",
    "rozmiar": "wielkość przedmiotu lub zjawiska, format",
    "rzeźbić": "tworzyć rzeźbę w kamieniu, drewnie itp.; kształtować",
    "smakować": "mieć dobry smak; próbować potrawy",
    "spodobać": "przypaść do gustu, wywrzeć dobre wrażenie",
    "spotykać": "natrafiać na kogoś, schodzić się w umówionym miejscu",
    "sprawiać": "powodować, wywoływać; kupować coś sobie lub komuś",
    "spędzać": "trawić czas; zganiać w jedno miejsce",
    "spędzić": "przeżyć określony czas; zgonić z jakiegoś miejsca",
    "stawiać": "umieszczać pionowo; wznosić budynek; fundować",
    "stracić": "ponieść stratę, przestać posiadać",
    "strudzić": "bardzo zmęczyć długim wysiłkiem",
    "studzić": "obniżać temperaturę czegoś gorącego; hamować zapał",
    "szanować": "darzyć szacunkiem; dbać o coś, oszczędzać",
    "szpital": "zakład leczniczy dla chorych wymagających stałej opieki",
    "słabość": "brak sił, ułomność; szczególna skłonność do czegoś",
    "słuchać": "odbierać dźwięki uchem; być posłusznym",
    "tańczyć": "poruszać się w rytm muzyki, wykonywać taniec",
    "torebka": "niewielka torba damska lub papierowe opakowanie",
    "trening": "ćwiczenia rozwijające sprawność fizyczną lub umiejętność",
    "troszkę": "odrobinę, trochę, w niewielkim stopniu",
    "trzymać": "mieć w ręku, nie puszczać; przechowywać",
    "uciekać": "biegiem oddalać się przed zagrożeniem; upływać (o czasie)",
    "uczynić": "książk. zrobić, wykonać, spowodować",
    "uderzyć": "zadać cios; gwałtownie natrzeć lub zabrzmieć",
    "ugodzić": "trafić ciosem lub pociskiem; dotkliwie urazić",
    "ugładzić": "wygładzić powierzchnię; złagodzić formę wypowiedzi",
    "ujechać": "przebyć pewną odległość pojazdem lub konno",
    "ujeździć": "przyuczyć młodego konia do jazdy pod siodłem",
    "ukrywać": "chować przed wzrokiem innych; zatajać prawdę",
    "umierać": "kończyć życie, konań; zanikać",
    "upewnić": "utwierdzić w przekonaniu, sprawdzić dla pewności",
    "urzeźbić": "wyrzeźbić, ukształtować jak rzeźbę",
    "urządzić": "wyposażyć lokal; zorganizować imprezę",
    "usadzić": "posadzić na miejscu; pot. oblać na egzaminie",
    "usiedzieć": "wytrwać siedząc w jednym miejscu",
    "uspokoić": "przywrócić spokój, ukoić zdenerwowanie lub ból",
    "ustalić": "określić dokładnie, postanowić, stwierdzić",
    "ustawić": "postawić we właściwym miejscu lub porządku",
    "usłyszeć": "odebrać dźwięk słuchem; dowiedzieć się o czymś",
    "uwierzyć": "przyjąć coś za prawdę, zaufać komuś",
    "uwolnić": "dać wolność, oswobodzić z więzów lub obowiązku",
    "uwędzić": "poddać mięso lub rybę działaniu dymu",
    "uśmiech": "wyraz twarzy wyrażający radość lub życzliwość",
    "użyźnić": "uczynić glebę bardziej żyzną, urodzajną",
    "walczyć": "prowadzić walkę, zmagać się z przeciwnikiem",
    "wartość": "cecha określająca cenę lub znaczenie czegoś",
    "wiedźma": "w bajkach: czarownica; pot. złośliwa kobieta",
    "wleźć": "pot. wejść z trudem lub tam, gdzie nie należy",
    "wolność": "niezależność, swoboda działania, brak niewoli",
    "wrodzić": "wrodzić się: odziedziczyć cechy po przodkach",
    "wskakiwać": "skacząc, dostać się na coś lub do środka",
    "wstawać": "podnosić się z pozycji leżącej lub siedzącej; budzić się",
    "wstydzić": "odczuwać wstyd, zakłopotanie (wstydzić się)",
    "wybaczyć": "puścić w niepamięć urazę, darować winę",
    "wybierać": "dokonywać wyboru; wyjmować ze środka",
    "wybudzić": "przerwać głęboki sen lub narkozę",
    "wycofać": "cofnąć do tyłu; odwołać wniosek, produkt z obiegu",
    "wydarzyć": "wydarzyć się: mieć miejsce, zdarzyć się",
    "wydawać": "płacić pieniędzmi; publikować; wręczać",
    "wydział": "jednostka organizacyjna uczelni, urzędu lub sądu",
    "wyglądać": "mieć określony wygląd; patrzeć przez okno, oczekiwać",
    "wygryźć": "gryząc, wydrążyć otwór; pot. usunąć rywala ze stanowiska",
    "wyjechać": "udać się w podróż pojazdem, opuścić miejsce",
    "wykadzić": "okadzić dymem dla oczyszczenia lub zapachu",
    "wyluzować": "pot. odprężyć się, przestać się przejmować",
    "wymrozić": "zniszczyć mrozem; mocno wychłodzić",
    "wynudzić": "bardzo kogoś znudzić; nudząc, uprosić coś",
    "wyobrazić": "odtworzyć lub stworzyć obraz czegoś w myślach",
    "wypędzić": "zmusić do opuszczenia miejsca, wygnać",
    "wysadzić": "zatrzymać pojazd dla pasażera; zniszczyć ładunkiem wybuchowym",
    "wywieźć": "zabrać poza dane miejsce pojazdem",
    "wywodzić": "dowodzić w dłuższym wywodzie; wyprowadzać pochodzenie",
    "wywołać": "spowodować skutek; wezwać po nazwisku; obrobić film",
    "wyłazić": "pot. wychodzić powoli lub na wierzch; wypadać (o włosach)",
    "wyłudzić": "uzyskać coś podstępem, wykorzystując czyjąś łatwowierność",
    "wzbudzić": "wywołać uczucie, zainteresowanie lub prąd",
    "właśnie": "partykuła podkreślająca dokładność: dokładnie tak, przed chwilą",
    "włączyć": "uruchomić urządzenie; dołączyć do całości",
    "zabierać": "brać ze sobą; zajmować czas lub miejsce",
    "zabijać": "pozbawiać życia; przybijać gwoździami (np. deskami)",
    "zaczynać": "rozpoczynać czynność, stawać na początku",
    "zadzwonić": "wydać dźwięk dzwonka; zatelefonować",
    "zagrozić": "zapowiedzieć coś złego jako karę lub niebezpieczeństwo",
    "zagryźć": "zabić gryząc; przekąsić czymś po wypiciu",
    "zajmować": "brać w posiadanie, wypełniać przestrzeń lub czas",
    "zakadzić": "napełnić dymem z kadzidła",
    "zamiast": "w miejsce kogoś lub czegoś innego",
    "zamknąć": "zaryglować drzwi, wieko; zakończyć lub uwięzić",
    "zamrozić": "poddać działaniu mrozu; wstrzymać obrót środkami",
    "zamówić": "zlecić wykonanie lub dostarczenie towaru, usługi",
    "zanudzić": "zmęczyć długim, nudnym mówieniem",
    "zapytać": "zadać pytanie, zwrócić się o odpowiedź",
    "zapłacić": "uiścić należność pieniędzmi; ponieść konsekwencje",
    "zaradzić": "znaleźć środek na zło, pomóc w trudności",
    "zarówno": "spójnik zestawiający równorzędne człony (zarówno…, jak i…)",
    "zasadzić": "umieścić roślinę w ziemi; oprzeć na czymś",
    "zawodzić": "sprawiać zawód, psuć się; głośno lamentować",
    "zawęzić": "uczynić węższym, ograniczyć zakres",
    "zawęźlić": "związać w węzeł; skomplikować akcję",
    "załazić": "pot. dochodzić z trudem; zachodzić (np. za skórę)",
    "założyć": "umieścić na sobie lub na czymś; utworzyć instytucję",
    "zażydzić": "przestarz., pejor. zasiedlić ludnością żydowską",
    "zbierać": "gromadzić w jednym miejscu; zrywać owoce, grzyby",
    "zbliżyć": "przysunąć bliżej; uczynić sobie bliskim",
    "zbrodnia": "ciężkie przestępstwo, czyn haniebny",
    "zbrudzić": "uczynić brudnym, poplamić",
    "zbudzić": "przerwać sen, obudzić",
    "zbłądzić": "zejść z właściwej drogi, zgubić się; popełnić błąd",
    "zdarzyć": "zdarzyć się: nastąpić, przytrafić się",
    "zdradzić": "złamać wierność; wyjawić tajemnicę",
    "zdrowie": "dobry stan organizmu, brak choroby",
    "zgadzać": "zgadzać się: wyrażać zgodę, być zgodnym",
    "zgładzić": "pozbawić życia; wygładzić powierzchnię",
    "zgłosić": "powiadomić oficjalnie, przedstawić wniosek lub kandydata",
    "zjechać": "jechać w dół; przybyć tłumnie w jedno miejsce",
    "zjeździć": "odbyć wiele podróży po jakimś obszarze",
    "zluźnić": "uczynić luźniejszym, rozluźnić",
    "zmieniać": "wprowadzać zmiany, zastępować czymś innym",
    "zmienić": "uczynić innym, wymienić na nowe",
    "zmierzać": "iść w określonym kierunku; dążyć do celu",
    "zmrozić": "ścinać mrozem; przejąć grozą lub chłodem",
    "znudzić": "wywołać znużenie, zniechęcenie monotonią",
    "zobaczyć": "dostrzec wzrokiem, ujrzeć",
    "zohydzić": "uczynić ohydnym, obrzydzić komuś coś",
    "zostawać": "nie odchodzić z miejsca; stawać się kimś",
    "zsadzić": "pomóc zejść z wysoka (np. z konia, z wozu)",
    "łagodzić": "czynić mniej ostrym, uśmierzać ból lub spór",
    "śledzić": "potajemnie obserwować, iść czyimś tropem",
    "światło": "promieniowanie widzialne; źródło oświetlenia",
    "żartować": "mówić żarty, stroić kpiny, nie mówić poważnie",
}


# Bingo rows that fit on the card back above the buttons.
MAX_BINGOS = 5


def bingo_words(slowa: set[str], freq: dict[str, int]) -> list[str]:
    """Top 1000 7-letter racks ordered from most probable to least probable draw
    from the Polish Scrabble tile bag, picking the commonest word per rack."""
    racks: dict[str, list[str]] = defaultdict(list)
    for w in slowa:
        if len(w) == 7:
            racks["".join(sorted(w))].append(w)
    scored = []
    for rack, words in racks.items():
        ways = rack_probability_ways(rack)
        if ways == 0:
            continue
        words.sort(key=lambda w: (-freq.get(w, 0), w))
        best = words[0]
        scored.append((ways, freq.get(best, 0), len(words), rack, best))
    scored.sort(key=lambda x: (-x[0], -x[1], -x[2], x[3]))
    return [x[4] for x in scored[:1000]]


def fetch_defs(words: list[str]) -> None:
    """Fetch missing sjp.pl definitions into .cache/sjp_defs.json (network)."""
    import urllib.parse
    import urllib.request
    from concurrent.futures import ThreadPoolExecutor

    path = os.path.join(CACHE, "sjp_defs.json")
    defs = json.load(open(path, encoding="utf-8")) if os.path.exists(path) else {}
    todo = [w for w in words if w not in defs]
    print(f"fetching {len(todo)} definitions")

    def one(word):
        req = urllib.request.Request("https://sjp.pl/" + urllib.parse.quote(word), headers={"User-Agent": "Mozilla/5.0"})
        try:
            body = urllib.request.urlopen(req, timeout=15).read().decode("utf-8", errors="ignore")
        except Exception:
            return word, []
        blocks = re.findall(
            r"<b class=\"lg\"[^>]*><a[^>]*>(?:<span[^>]*>.*?</span>)?([^<]*)</a>([^<]*)</b></p>.*?"
            r"<p style=\"margin: \.5em 0; font: medium/1\.4 sans-serif; max-width: 34em; \">(.*?)</p>",
            body, re.S)
        out = []
        for a, b, d in blocks:
            d = html.unescape(re.sub(r"<[^>]+>", "", re.sub(r"<br\s*/?>", "; ", d))).strip()
            out.append([(a + b).strip(), re.sub(r"\s+", " ", re.sub(r"\s*;\s*;\s*", "; ", d))])
        return word, out

    with ThreadPoolExecutor(max_workers=8) as ex:
        for w, res in ex.map(one, todo):
            defs[w] = res
    json.dump(defs, open(path, "w", encoding="utf-8"), ensure_ascii=False)


def points(word: str) -> int:
    return sum(LETTER_PTS.get(c, 1) for c in word.lower())


def parse_pfs_html(filename: str, nlen: int) -> dict[str, str]:
    path = os.path.join(CACHE, filename)
    s = open(path, encoding="utf-8", errors="ignore").read()
    parts = re.split(r"<div[^>]*id=[\"\x27]tabs-wszystkie[\"\x27][^>]*>", s)
    s_main = re.sub(r"<br\s*/?>", "\n", parts[0])
    entries = {}
    for line in s_main.splitlines():
        m = re.search(
            r"<b>\s*([A-ZĄĆĘŁŃÓŚŹŻ]{" + str(nlen) + r"})(?:\s*\(([^)]+)\))?\s*</b>\s*(.*)",
            line,
        )
        if m:
            w = m.group(1).lower()
            extra = m.group(2)
            d = html.unescape(re.sub(r"<[^>]+>", "", m.group(3))).strip()
            d = re.sub(r"^[\s\-–—:]+", "", d).strip()
            if extra:
                d = f"({extra}) {d}"
            entries[w] = d
    return entries


def clean_gloss(d: str, limit: int = 105) -> str:
    d = d.replace(";;", ";").replace("\t", " ").strip()
    d = re.sub(r"\s+", " ", d)
    if len(d) <= limit:
        return d
    cut = d[:limit].rsplit(" ", 1)[0].rstrip(" ,;:-")
    return cut + "…"


def hooks(word: str, slowa: set[str]) -> tuple[str, str]:
    pre = [c.upper() for c in ALPHABET if (c + word) in slowa]
    suf = [c.upper() for c in ALPHABET if (word + c) in slowa]
    w_up = word.upper()
    pre_s = f"[{''.join(pre[:14])}]-{w_up}" if pre else "brak przedłużek z przodu"
    suf_s = f"{w_up}-[{''.join(suf[:14])}]" if suf else "brak przedłużek z tyłu"
    return pre_s, suf_s


def write_deck(path: str, rows: list[tuple[int, str, str, str, str, str, str]]) -> None:
    with open(path, "w", encoding="utf-8", newline="") as f:
        w = csv.writer(f, delimiter="\t", lineterminator="\n")
        w.writerow(["rank", "headword", "pos", "pl", "ru", "pl_ex", "note"])
        for r in rows:
            w.writerow(r)
    print(f"wrote {path} ({len(rows)} cards)")


def main() -> None:
    with zipfile.ZipFile(os.path.join(CACHE, "sjp-20260901.zip")) as z:
        slowa = set(z.read("slowa.txt").decode("utf-8").splitlines())

    form2lemmas: dict[str, list[str]] = defaultdict(list)
    with zipfile.ZipFile(os.path.join(CACHE, "sjp-odm-20260901.zip")) as z:
        for line in z.read("odm.txt").decode("utf-8").splitlines():
            parts = [p.strip() for p in line.split(",") if p.strip()]
            if not parts:
                continue
            lemma = parts[0].lower()
            for p in parts:
                pl = p.lower()
                if pl in slowa and lemma not in form2lemmas[pl]:
                    form2lemmas[pl].append(lemma)

    anagrams: dict[str, list[str]] = defaultdict(list)
    for w in slowa:
        if 2 <= len(w) <= 7:
            anagrams["".join(sorted(w))].append(w)

    freq: dict[str, int] = {}
    with open(os.path.join(CACHE, "pl_50k.txt"), encoding="utf-8") as f:
        for line in f:
            p = line.split()
            if len(p) == 2:
                freq[p[0].lower()] = int(p[1])

    if "--fetch-defs" in sys.argv:
        need = set()
        for w in bingo_words(slowa, freq):
            need.update(a for a in anagrams["".join(sorted(w))])
        fetch_defs(sorted(need))

    sjp_defs: dict[str, list[list[str]]] = json.load(
        open(os.path.join(CACHE, "sjp_defs.json"), encoding="utf-8")
    )

    pfs_2 = parse_pfs_html("pfs_dwojki.html", 2)
    pfs_3 = parse_pfs_html("pfs_trojki.html", 3)

    def lookup_gloss(w: str) -> tuple[str, str]:
        lemmas = form2lemmas.get(w, [w])
        base = lemmas[0]
        if w in pfs_2:
            return pfs_2[w], base
        if w in pfs_3:
            return pfs_3[w], base
        entries = sjp_defs.get(w, [])
        if entries:
            head, d = entries[0]
            if head and head.lower() != w and f"od {head}" not in d.lower():
                d = f"od {head.upper()}: {d}"
            return d, head.lower() if head else base
        for lem in lemmas:
            lem_entries = sjp_defs.get(lem, [])
            if lem_entries:
                head, d = lem_entries[0]
                prefix = f"od {(head or lem).upper()}: " if lem != w else ""
                return prefix + d, lem
            if lem in FALLBACK_LEMMA_GLOSS:
                prefix = f"od {lem.upper()}: " if lem != w else ""
                return prefix + FALLBACK_LEMMA_GLOSS[lem], lem
        return f"forma od: {', '.join(l.upper() for l in lemmas[:3])}", base

    def make_card(rank: int, w: str, tag: str) -> tuple[int, str, str, str, str, str, str]:
        pts = points(w)
        pos = f"{tag} · {pts} pkt"
        raw_gloss, base = lookup_gloss(w)
        gloss = clean_gloss(raw_gloss, 100)
        pre_s, suf_s = hooks(w, slowa)
        others = [a.upper() for a in sorted(anagrams["".join(sorted(w))]) if a != w]
        if len(w) == 7:
            # Front shows only this rack (see Language::rack_front); the back
            # lists every bingo it makes.
            ru_line = "".join(sorted(w.upper(), key=lambda c: ALPHABET.index(c.lower())))
            all_bingos = [w.upper()] + others
            ex_line = f"binga: {', '.join(all_bingos[:6])}"
            if len(all_bingos) > 1:
                pos = f"{tag} · {pts} pkt · {len(all_bingos)} słowa"
        else:
            ru_line = pre_s
            ex_line = suf_s
        notes = []
        if base and base != w and f"od {base.upper()}" not in gloss:
            notes.append(f"od: {base}")
        if others and len(w) != 7:
            notes.append(f"anagramy: {', '.join(others[:4])}")
        note = " · ".join(notes)[:75]
        if len(w) == 7:
            # Structured list for the device's bingo back / detail views:
            # WORD|front hooks|back hooks|definition, entries joined by "^".
            entries = []
            for b in all_bingos[:MAX_BINGOS]:
                bl = b.lower()
                pre = "".join(c.upper() for c in ALPHABET if c + bl in slowa)
                suf = "".join(c.upper() for c in ALPHABET if bl + c in slowa)
                g = clean_gloss(lookup_gloss(bl)[0], 170).replace("|", "/").replace("^", " ")
                entries.append(f"{b}|{pre}|{suf}|{g}")
            note = "^".join(entries)
        return (rank, w.upper(), pos, gloss, ru_line, ex_line, note)

    # 1. 2-letter words (all 129 OSPS words, alphabetical)
    w2_list = sorted(pfs_2.keys())
    write_deck(
        os.path.join(DATA, "pl_scrabble_2.tsv"),
        [make_card(i, w, "2-lit.") for i, w in enumerate(w2_list, 1)],
    )

    # 2. 3-letter words (all 1519 OSPS words, sorted by frequency then alphabetically)
    w3_list = sorted(pfs_3.keys(), key=lambda w: (-freq.get(w, 0), w))
    write_deck(
        os.path.join(DATA, "pl_scrabble_3.tsv"),
        [make_card(i, w, "3-lit.") for i, w in enumerate(w3_list, 1)],
    )

    # 3. 7-letter bingos (top 1000 racks by frequency of their commonest word;
    # one card per rack, since the front shows only the rack).
    w7_list = bingo_words(slowa, freq)
    write_deck(
        os.path.join(DATA, "pl_scrabble_7.tsv"),
        [make_card(i, w, "bingo") for i, w in enumerate(w7_list, 1)],
    )

    # 4. Words with Ź (all 3-5 letter words + top 6-7 letter words = 1000 cards)
    # Use OSPS 3-letter filter for len==3 so non-OSPS 3-letter words are excluded.
    wz_candidates = [
        w for w in slowa
        if "ź" in w and 3 <= len(w) <= 7 and (len(w) != 3 or w in pfs_3)
    ]
    wz_list = sorted(wz_candidates, key=lambda w: (len(w), -freq.get(w, 0), w))[:1000]
    write_deck(
        os.path.join(DATA, "pl_scrabble_z.tsv"),
        [make_card(i, w, f"ź · {len(w)}-lit.") for i, w in enumerate(wz_list, 1)],
    )


if __name__ == "__main__":
    main()
