//! Kinds of places, by OpenStreetMap tag, with the words people search
//! them by in several languages, and how far they may be worth going for.

use std::sync::OnceLock;

use crate::text;

/// A kind of place.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Category {
    /// The tag that marks it, `key=value`.
    pub key: &'static str,
    /// An English name for it.
    pub label: &'static str,
    /// How far a place of this kind stays relevant to a search, metres:
    /// a café round the corner, a city across the country.
    pub reach: f64,
    /// Words that ask for it, English, French, German, Italian, Spanish,
    /// Dutch and Chinese.
    pub words: &'static [&'static str],
}

macro_rules! cats {
    ($($key:literal, $label:literal, $reach:expr, [$($w:literal),* $(,)?];)*) => {
        &[$(Category { key: $key, label: $label, reach: $reach, words: &[$($w),*] }),*]
    };
}

static CATEGORIES: &[Category] = cats! {
    "amenity=cafe", "Café", 2_000.0, ["cafe", "coffee", "coffee shop", "kaffee", "caffe", "cafeteria", "koffie", "咖啡", "咖啡馆"];
    "amenity=restaurant", "Restaurant", 3_000.0, ["restaurant", "food", "dinner", "lunch", "eat", "ristorante", "restaurante", "gaststatte", "essen", "eten", "餐厅", "饭店", "餐馆"];
    "amenity=fast_food", "Fast food", 2_000.0, ["fast food", "burger", "kebab", "takeaway", "snack", "imbiss", "comida rapida", "快餐"];
    "amenity=bar", "Bar", 2_000.0, ["bar", "cocktail", "kneipe", "酒吧"];
    "amenity=pub", "Pub", 2_000.0, ["pub", "beer", "bier", "birreria", "cerveceria", "kroeg", "啤酒"];
    "amenity=ice_cream", "Ice cream", 1_500.0, ["ice cream", "gelato", "glace", "eis", "helado", "ijs", "冰淇淋"];
    "amenity=pharmacy", "Pharmacy", 3_000.0, ["pharmacy", "chemist", "drugstore", "pharmacie", "apotheke", "farmacia", "apotheek", "药店", "药房"];
    "amenity=hospital", "Hospital", 20_000.0, ["hospital", "hopital", "krankenhaus", "klinikum", "ospedale", "ziekenhuis", "医院"];
    "amenity=clinic", "Clinic", 5_000.0, ["clinic", "clinique", "klinik", "clinica", "kliniek", "诊所"];
    "amenity=doctors", "Doctor", 5_000.0, ["doctor", "medecin", "arzt", "medico", "huisarts", "医生"];
    "amenity=dentist", "Dentist", 5_000.0, ["dentist", "dentiste", "zahnarzt", "dentista", "tandarts", "牙医"];
    "amenity=bank", "Bank", 3_000.0, ["bank", "banque", "banca", "banco", "银行"];
    "amenity=atm", "ATM", 2_000.0, ["atm", "cash", "cash machine", "distributeur", "geldautomat", "bancomat", "cajero", "pinautomaat", "取款机", "自动取款机"];
    "amenity=fuel", "Fuel", 10_000.0, ["fuel", "gas station", "petrol", "petrol station", "station service", "essence", "tankstelle", "benzina", "distributore", "gasolinera", "tankstation", "加油站"];
    "amenity=charging_station", "Charging station", 10_000.0, ["charging station", "ev charger", "charger", "borne de recharge", "ladestation", "ricarica", "electrolinera", "laadpaal", "充电站"];
    "amenity=parking", "Parking", 2_000.0, ["parking", "car park", "parking lot", "parkplatz", "parkhaus", "parcheggio", "aparcamiento", "parkeerplaats", "停车场"];
    "amenity=bicycle_rental", "Bicycle rental", 3_000.0, ["bike rental", "bicycle rental", "velo", "location velo", "fahrradverleih", "noleggio bici", "alquiler bicicletas", "fietsverhuur", "自行车租赁"];
    "amenity=car_rental", "Car rental", 10_000.0, ["car rental", "rent a car", "location voiture", "autovermietung", "autonoleggio", "alquiler coches", "autoverhuur", "租车"];
    "amenity=taxi", "Taxi", 3_000.0, ["taxi", "cab", "出租车"];
    "amenity=toilets", "Toilets", 1_000.0, ["toilet", "toilets", "restroom", "wc", "toilettes", "toilette", "bagno", "aseo", "servicios", "厕所", "洗手间"];
    "amenity=drinking_water", "Drinking water", 1_000.0, ["drinking water", "water", "fontaine", "trinkwasser", "fontanella", "agua potable", "drinkwater", "饮用水"];
    "amenity=police", "Police", 10_000.0, ["police", "polizei", "polizia", "carabinieri", "policia", "politie", "警察", "派出所"];
    "amenity=post_office", "Post office", 5_000.0, ["post office", "post", "poste", "la poste", "postamt", "ufficio postale", "correos", "postkantoor", "邮局"];
    "amenity=school", "School", 5_000.0, ["school", "ecole", "schule", "scuola", "escuela", "colegio", "学校"];
    "amenity=university", "University", 20_000.0, ["university", "universite", "universitat", "universita", "universidad", "universiteit", "大学"];
    "amenity=library", "Library", 5_000.0, ["library", "bibliotheque", "bibliothek", "biblioteca", "bibliotheek", "图书馆"];
    "amenity=cinema", "Cinema", 10_000.0, ["cinema", "movie", "movies", "movie theater", "kino", "cine", "bioscoop", "电影院"];
    "amenity=theatre", "Theatre", 10_000.0, ["theatre", "theater", "teatro", "剧院"];
    "amenity=place_of_worship", "Place of worship", 5_000.0, ["church", "mosque", "synagogue", "temple", "eglise", "kirche", "chiesa", "iglesia", "kerk", "教堂", "寺庙"];
    "amenity=marketplace", "Market", 5_000.0, ["market", "marche", "markt", "mercato", "mercado", "市场"];
    "amenity=bus_station", "Bus station", 10_000.0, ["bus station", "gare routiere", "busbahnhof", "autostazione", "estacion de autobuses", "busstation", "汽车站"];
    "amenity=townhall", "Town hall", 10_000.0, ["town hall", "city hall", "mairie", "hotel de ville", "rathaus", "municipio", "ayuntamiento", "gemeentehuis", "市政厅"];
    "shop=supermarket", "Supermarket", 3_000.0, ["supermarket", "grocery", "groceries", "supermarche", "supermarkt", "supermercato", "supermercado", "超市"];
    "shop=convenience", "Convenience store", 1_500.0, ["convenience store", "corner shop", "epicerie", "spatkauf", "alimentari", "tienda", "便利店"];
    "shop=bakery", "Bakery", 2_000.0, ["bakery", "bread", "boulangerie", "backerei", "backer", "panetteria", "forno", "panaderia", "bakkerij", "bakker", "面包店"];
    "shop=butcher", "Butcher", 2_000.0, ["butcher", "boucherie", "metzgerei", "macelleria", "carniceria", "slager", "肉店"];
    "shop=clothes", "Clothes", 3_000.0, ["clothes", "clothing", "fashion", "vetements", "kleidung", "abbigliamento", "ropa", "kleding", "服装"];
    "shop=shoes", "Shoes", 3_000.0, ["shoes", "chaussures", "schuhe", "scarpe", "zapateria", "schoenen", "鞋店"];
    "shop=books", "Books", 3_000.0, ["books", "bookshop", "bookstore", "librairie", "buchhandlung", "libreria", "boekhandel", "书店"];
    "shop=hairdresser", "Hairdresser", 2_000.0, ["hairdresser", "barber", "coiffeur", "friseur", "parrucchiere", "peluqueria", "kapper", "理发店"];
    "shop=florist", "Florist", 2_000.0, ["florist", "flowers", "fleuriste", "blumen", "fiorista", "floristeria", "bloemist", "花店"];
    "shop=electronics", "Electronics", 5_000.0, ["electronics", "electronique", "elektronik", "elettronica", "electronica", "电器"];
    "shop=mobile_phone", "Mobile phones", 3_000.0, ["phone shop", "mobile phone", "telephonie", "handy", "telefonia", "手机店"];
    "shop=optician", "Optician", 3_000.0, ["optician", "glasses", "opticien", "optiker", "ottico", "optica", "opticien", "眼镜店"];
    "shop=jewelry", "Jewellery", 3_000.0, ["jewelry", "jewellery", "bijouterie", "juwelier", "gioielleria", "joyeria", "珠宝"];
    "shop=department_store", "Department store", 10_000.0, ["department store", "grand magasin", "kaufhaus", "grandi magazzini", "grandes almacenes", "warenhuis", "百货"];
    "shop=mall", "Shopping centre", 10_000.0, ["mall", "shopping centre", "shopping center", "centre commercial", "einkaufszentrum", "centro commerciale", "centro comercial", "winkelcentrum", "商场", "购物中心"];
    "tourism=hotel", "Hotel", 10_000.0, ["hotel", "albergo", "酒店", "宾馆"];
    "tourism=hostel", "Hostel", 10_000.0, ["hostel", "auberge de jeunesse", "jugendherberge", "ostello", "albergue", "青年旅舍"];
    "tourism=guest_house", "Guest house", 10_000.0, ["guest house", "bed and breakfast", "chambre d hote", "pension", "gasthaus", "pensione", "pension", "民宿"];
    "tourism=camp_site", "Campsite", 20_000.0, ["campsite", "camping", "campground", "campeggio", "露营地"];
    "tourism=museum", "Museum", 10_000.0, ["museum", "musee", "museo", "博物馆"];
    "tourism=gallery", "Gallery", 10_000.0, ["gallery", "art gallery", "galerie", "galleria", "galeria", "画廊"];
    "tourism=viewpoint", "Viewpoint", 10_000.0, ["viewpoint", "view", "belvedere", "point de vue", "aussichtspunkt", "mirador", "uitzichtpunt", "观景台"];
    "tourism=attraction", "Attraction", 20_000.0, ["attraction", "sight", "sights", "sehenswurdigkeit", "attrazione", "atraccion", "景点"];
    "tourism=information", "Tourist information", 5_000.0, ["tourist information", "information", "office de tourisme", "touristeninformation", "informazioni", "informacion turistica", "游客中心"];
    "tourism=zoo", "Zoo", 30_000.0, ["zoo", "jardin zoologique", "tierpark", "动物园"];
    "leisure=park", "Park", 5_000.0, ["park", "parc", "jardin", "garten", "parco", "parque", "公园"];
    "leisure=playground", "Playground", 2_000.0, ["playground", "aire de jeux", "spielplatz", "parco giochi", "parque infantil", "speeltuin", "游乐场"];
    "leisure=sports_centre", "Sports centre", 5_000.0, ["sports centre", "sports center", "centre sportif", "sportzentrum", "centro sportivo", "polideportivo", "sportcentrum", "体育中心"];
    "leisure=stadium", "Stadium", 20_000.0, ["stadium", "stade", "stadion", "stadio", "estadio", "体育场"];
    "leisure=swimming_pool", "Swimming pool", 5_000.0, ["swimming pool", "pool", "piscine", "schwimmbad", "piscina", "zwembad", "游泳池"];
    "leisure=fitness_centre", "Gym", 3_000.0, ["gym", "fitness", "salle de sport", "fitnessstudio", "palestra", "gimnasio", "sportschool", "健身房"];
    "leisure=marina", "Marina", 10_000.0, ["marina", "harbour", "harbor", "port", "hafen", "porto", "puerto", "haven", "码头", "港口"];
    "natural=beach", "Beach", 20_000.0, ["beach", "plage", "strand", "spiaggia", "playa", "海滩"];
    "natural=peak", "Peak", 30_000.0, ["peak", "mountain", "summit", "sommet", "gipfel", "berg", "vetta", "cima", "pico", "山峰"];
    "railway=station", "Railway station", 30_000.0, ["station", "train station", "railway station", "gare", "bahnhof", "stazione", "estacion", "treinstation", "火车站"];
    "railway=tram_stop", "Tram stop", 2_000.0, ["tram", "tram stop", "arret de tram", "strassenbahn", "fermata del tram", "parada de tranvia", "tramhalte", "电车站"];
    "highway=bus_stop", "Bus stop", 1_500.0, ["bus stop", "bus", "arret de bus", "bushaltestelle", "haltestelle", "fermata", "parada de autobus", "bushalte", "公交站"];
    "aeroway=aerodrome", "Airport", 100_000.0, ["airport", "aeroport", "flughafen", "aeroporto", "aeropuerto", "luchthaven", "机场"];
    "place=city", "City", 200_000.0, ["city", "ville", "stadt", "citta", "ciudad", "stad", "城市"];
    "place=town", "Town", 50_000.0, ["town", "bourg", "kleinstadt", "cittadina", "pueblo", "城镇"];
    "place=village", "Village", 20_000.0, ["village", "dorf", "villaggio", "aldea", "dorp", "村"];
    "place=hamlet", "Hamlet", 10_000.0, ["hamlet", "hameau", "weiler", "frazione", "gehucht"];
    "place=suburb", "Suburb", 10_000.0, ["suburb", "district", "quartier", "stadtteil", "quartiere", "barrio", "wijk", "区"];
    "place=neighbourhood", "Neighbourhood", 5_000.0, ["neighbourhood", "neighborhood", "quartier", "viertel", "rione", "buurt", "社区"];
    "place=locality", "Locality", 5_000.0, ["locality", "lieu dit", "flur", "localita"];
    "highway=street", "Street", 10_000.0, ["street", "road", "rue", "avenue", "strasse", "via", "calle", "straat", "街", "路"];
    "place=address", "Address", 10_000.0, ["address", "adresse", "indirizzo", "direccion", "adres", "地址"];
};

/// Every category the crate knows.
pub fn categories() -> &'static [Category] {
    CATEGORIES
}

/// The category for a tag, `key=value`.
pub fn category(key: &str) -> Option<&'static Category> {
    CATEGORIES.iter().find(|c| c.key == key)
}

/// The words of every category, tokenized: (words, category index).
pub(crate) fn phrases() -> &'static [(Vec<String>, usize)] {
    static PHRASES: OnceLock<Vec<(Vec<String>, usize)>> = OnceLock::new();
    PHRASES.get_or_init(|| {
        let mut out = Vec::new();
        for (i, c) in CATEGORIES.iter().enumerate() {
            for w in c.words {
                out.push((text::tokens(w), i));
            }
        }
        // Longer phrases first, so "coffee shop" wins over "shop".
        out.sort_by_key(|(t, _)| std::cmp::Reverse(t.len()));
        out
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_well_formed() {
        let mut keys: Vec<_> = categories().iter().map(|c| c.key).collect();
        keys.sort_unstable();
        let n = keys.len();
        keys.dedup();
        assert_eq!(keys.len(), n, "duplicate category keys");
        assert!(
            categories()
                .iter()
                .all(|c| c.key.contains('=') && !c.words.is_empty() && c.reach > 0.0)
        );
        assert_eq!(category("amenity=cafe").unwrap().label, "Café");
        assert!(phrases().iter().any(|(t, _)| t == &["咖", "啡"]));
    }
}
