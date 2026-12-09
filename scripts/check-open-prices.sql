-- Checks every Open Prices row of data/catalog.csv against the dataset it
-- came from: the price id exists, it was seen at a US Whole Foods Market, and
-- the catalogue holds that observation's regular price and date.
--
-- Run from the repository root (needs duckdb and a network connection):
--   duckdb -bail < scripts/check-open-prices.sql
-- It reads the dataset at the revision the catalogue was made from
-- (2026-12-08). To check against a downloaded copy, or against the latest
-- revision (.../resolve/main/prices.parquet), name it:
--   OPEN_PRICES_PARQUET=/path/to/prices.parquet duckdb -bail < scripts/check-open-prices.sql
--
-- It prints one line per row and fails if any line is not ok.

SET VARIABLE open_prices = coalesce(
    nullif(getenv('OPEN_PRICES_PARQUET'), ''),
    'https://huggingface.co/datasets/openfoodfacts/open-prices/resolve/ea70c02375b5377ee202044af9152d74f6cde00a/prices.parquet'
);

CREATE TEMP TABLE catalogue AS
SELECT ingredient, store, brand, unit, price::DECIMAL(9, 2) AS price, on_sale, price_source, price_date,
       try_cast(regexp_extract(price_source, '^open-prices:(\d+)$', 1) AS BIGINT) AS price_id
FROM read_csv('data/catalog.csv', header = true, all_varchar = true);

CREATE TEMP TABLE seen AS
SELECT id, currency, duplicate_of, location_osm_name, location_osm_address_country_code AS country,
       location_osm_address_city AS city, product_product_name AS product,
       product_quantity AS pack, coalesce(price_without_discount, price)::DECIMAL(9, 2) AS regular_price,
       strftime(date, '%Y-%m-%d') AS seen_on
FROM read_parquet(getvariable('open_prices'))
WHERE id IN (SELECT price_id FROM catalogue WHERE price_id IS NOT NULL);

CREATE TEMP TABLE checked AS
SELECT c.ingredient, c.brand, c.unit, c.price, c.price_date, c.price_id, s.product, s.pack, s.city,
       CASE
           WHEN c.store <> 'Whole Foods' THEN 'not a Whole Foods row'
           WHEN s.id IS NULL THEN 'price id not in Open Prices'
           WHEN s.duplicate_of IS NOT NULL THEN 'a duplicate of price ' || s.duplicate_of
           WHEN s.currency <> 'USD' THEN 'not in US dollars'
           WHEN s.country IS DISTINCT FROM 'US' THEN 'not seen in the US'
           WHEN s.location_osm_name NOT ILIKE 'whole foods%' THEN 'not seen at Whole Foods'
           WHEN s.regular_price <> c.price THEN 'price is ' || s.regular_price
           WHEN s.seen_on <> c.price_date THEN 'date is ' || s.seen_on
           WHEN c.on_sale <> 'false' THEN 'on_sale must be false: the regular price is kept'
           ELSE 'ok'
       END AS result
FROM catalogue c
LEFT JOIN seen s ON s.id = c.price_id
WHERE c.price_source LIKE 'open-prices%';

SELECT * FROM checked ORDER BY ingredient;

-- A price source is `estimate` or `open-prices:<id>`, and nothing else.
SELECT CASE
           WHEN count(*) > 0
               THEN error('unknown price_source: '
                          || string_agg(ingredient || ' at ' || store || ' (' || coalesce(price_source, 'empty') || ')', ', '))
           ELSE 'price sources ok'
       END AS sources
FROM catalogue
WHERE price_source IS DISTINCT FROM 'estimate' AND price_id IS NULL;

SELECT CASE
           WHEN count(*) = 0 THEN error('no Open Prices rows in data/catalog.csv')
           WHEN count(*) FILTER (WHERE result <> 'ok') > 0
               THEN error(count(*) FILTER (WHERE result <> 'ok') || ' Open Prices rows do not match: '
                          || string_agg(ingredient || ' (' || result || ')', ', ') FILTER (WHERE result <> 'ok'))
           ELSE count(*) || ' Open Prices rows match'
       END AS summary
FROM checked;
