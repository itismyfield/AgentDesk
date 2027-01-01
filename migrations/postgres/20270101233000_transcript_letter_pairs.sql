CREATE FUNCTION transcript_letter_pairs(body text) RETURNS bigint[]
LANGUAGE sql IMMUTABLE PARALLEL SAFE COST 10000
AS $$
    SELECT COALESCE(array_agg(ascii(pairs.a) * 2097152::bigint + ascii(pairs.b)), '{}')
      FROM (SELECT string_to_array(lower(body), NULL) AS letters OFFSET 0) split,
           unnest(split.letters, split.letters[2:]) AS pairs(a, b)
     WHERE pairs.b IS NOT NULL
$$;
